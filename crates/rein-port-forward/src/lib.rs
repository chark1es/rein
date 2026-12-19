//! A loopback listener that hands each connection to the app (ADR-158).
//!
//! The desktop and phone shells forward a dev server on another computer to
//! this device: the shell listens on `127.0.0.1`, on the server's own port
//! when nothing here serves it (ADR-205), and the app
//! carries each accepted connection's bytes through a preview tunnel to the
//! computer that runs the server. This crate is the shell's half, with no
//! async runtime and no dependency, so both shells and this workspace's tests
//! use the same code.
//!
//! The app reads [`Event`]s with [`Forward::next_events`] (a long poll), and
//! answers with [`Forward::write`], [`Forward::credit`], [`Forward::eof`] and
//! [`Forward::close`]. A connection's reader sends at most [`WINDOW`] bytes
//! the app has not credited, so a slow tunnel slows the browser instead of
//! filling memory.
//!
//! The accept loop backs off on errors instead of spinning, and reports
//! [`Event::ListenerLost`] when its listener is gone (an OS that reclaims a
//! suspended app's sockets), so the app can make a new one. On Linux a
//! connection from another user's process is refused.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// Bytes a connection may send before the app credits them; the tunnel's own
/// window, so the app never holds more than the daemon accepts.
pub const WINDOW: u64 = 256 * 1024;

/// Largest piece read from a connection at once; the tunnel's frame size.
pub const CHUNK: usize = 32 * 1024;

/// Connections one forward holds at once. A browser opens about six.
pub const MAX_CONNECTIONS: usize = 64;

/// Something that happened on a forward.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A connection was accepted.
    Opened(u32),
    /// Bytes the connection sent.
    Data(u32, Vec<u8>),
    /// The connection will send nothing more.
    Eof(u32),
    /// The connection ended without the app closing it.
    Closed(u32, Option<String>),
    /// The listener is gone: nothing more is accepted on this forward.
    ListenerLost(Option<String>),
}

impl Event {
    fn tag(&self) -> u8 {
        match self {
            Self::Opened(_) => 1,
            Self::Data(..) => 2,
            Self::Eof(_) => 3,
            Self::Closed(..) => 4,
            Self::ListenerLost(_) => 5,
        }
    }

    fn connection(&self) -> u32 {
        match self {
            Self::Opened(id) | Self::Data(id, _) | Self::Eof(id) | Self::Closed(id, _) => *id,
            Self::ListenerLost(_) => 0,
        }
    }

    fn payload(&self) -> &[u8] {
        match self {
            Self::Data(_, bytes) => bytes,
            Self::Closed(_, Some(message)) | Self::ListenerLost(Some(message)) => {
                message.as_bytes()
            }
            Self::Opened(_) | Self::Eof(_) | Self::Closed(_, None) | Self::ListenerLost(None) => {
                &[]
            }
        }
    }
}

/// Encodes events for the app: per event a kind byte (1 opened, 2 data,
/// 3 eof, 4 closed, 5 listener lost), the connection id (0 for a lost
/// listener) and the payload length as little-endian `u32`s, then the
/// payload (data, or a closed or lost message). An app older than kind 5
/// stops reading at it, which loses nothing: nothing follows it.
pub fn encode_events(events: &[Event]) -> Vec<u8> {
    let size = events.iter().map(|event| 9 + event.payload().len()).sum();
    let mut out = Vec::with_capacity(size);
    for event in events {
        out.push(event.tag());
        out.extend_from_slice(&event.connection().to_le_bytes());
        let payload = event.payload();
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    }
    out
}

/// Largest body one `forward_write` may carry. The app writes one tunnel
/// frame at a time, at most [`CHUNK`] bytes; this leaves room and still
/// bounds what a malformed call can make the shell allocate.
pub const MAX_WRITE: usize = 4 * CHUNK;

/// The bytes of a `forward_write` body that arrived as JSON.
///
/// Tauri delivers a `Uint8Array` as raw bytes on the desktop and on iOS, but
/// Android's IPC always carries JSON, so the same body arrives there as an
/// array of numbers. `numbers` is that array's items, each `None` when it is
/// not a whole number. Anything past [`MAX_WRITE`] or outside `0..=255` is
/// refused rather than truncated.
pub fn bytes_from_json_array(
    numbers: impl ExactSizeIterator<Item = Option<u64>>,
) -> Result<Vec<u8>, String> {
    if numbers.len() > MAX_WRITE {
        return Err(format!("a write may carry at most {MAX_WRITE} bytes"));
    }
    numbers
        .map(|number| {
            number
                .and_then(|value| u8::try_from(value).ok())
                .ok_or_else(|| "the body must be an array of bytes".to_owned())
        })
        .collect()
}

/// The bytes of a `forward_write` body sent as standard base64 (with or
/// without padding), the other form a JSON-only IPC can carry.
pub fn bytes_from_base64(text: &str) -> Result<Vec<u8>, String> {
    fn value(symbol: u8) -> Option<u32> {
        Some(match symbol {
            b'A'..=b'Z' => symbol - b'A',
            b'a'..=b'z' => symbol - b'a' + 26,
            b'0'..=b'9' => symbol - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let text = text.trim_end_matches('=').as_bytes();
    if text.len() % 4 == 1 || text.len() / 4 * 3 > MAX_WRITE {
        return Err("the body is not base64 of at most one write".to_owned());
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for group in text.chunks(4) {
        let mut word = 0u32;
        for (index, &symbol) in group.iter().enumerate() {
            let bits = value(symbol).ok_or_else(|| "the body is not base64".to_owned())?;
            word |= bits << (18 - 6 * index);
        }
        let bytes = word.to_be_bytes();
        out.extend_from_slice(&bytes[1..group.len()]);
    }
    if out.len() > MAX_WRITE {
        return Err(format!("a write may carry at most {MAX_WRITE} bytes"));
    }
    Ok(out)
}

/// `bytes` as standard padded base64: how `forward_next` answers on a
/// JSON-only IPC (Android), a third of the size of an array of numbers and
/// one string to parse (ADR-205).
pub fn encode_base64(bytes: &[u8]) -> String {
    const SYMBOLS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let word = group.iter().enumerate().fold(0u32, |word, (index, byte)| {
            word | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= group.len() {
                out.push(char::from(
                    SYMBOLS[(word >> (18 - 6 * index)) as usize & 63],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

struct Credit {
    /// Bytes the app has credited.
    total: Mutex<u64>,
    changed: Condvar,
}

struct Connection {
    /// The one handle the reader, writes, EOF and close all use.
    stream: Arc<TcpStream>,
    credit: Arc<Credit>,
    /// Set when the app closed it, so its reader reports nothing more.
    closed: Arc<AtomicBool>,
}

struct Shared {
    connections: Mutex<HashMap<u32, Connection>>,
    events: Sender<Event>,
    stopped: AtomicBool,
    next: AtomicU32,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Connection>> {
        self.connections.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// One loopback listener and its connections. Dropping it stops it.
pub struct Forward {
    port: u16,
    shared: Arc<Shared>,
    events: Mutex<Receiver<Event>>,
}

impl std::fmt::Debug for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forward")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// Free ports tried before giving up on one that IPv6 here does not serve.
const EPHEMERAL_ATTEMPTS: usize = 8;

/// Whether nothing here holds `port` on any of `hosts`. Only "in use" counts:
/// a family this machine lacks cannot answer `localhost` either.
fn free_on(port: u16, hosts: &[IpAddr]) -> bool {
    hosts
        .iter()
        .all(|host| match TcpListener::bind((*host, port)) {
            Ok(_) => true,
            Err(error) => error.kind() != io::ErrorKind::AddrInUse,
        })
}

/// The forward's listener: on `127.0.0.1:<prefer>` when no server here
/// answers that port on any loopback name, so `localhost:<port>` means the
/// same page on both machines; else on a free port `::1` does not serve
/// either, since `localhost` names both.
fn bind_forward(prefer: Option<u16>) -> io::Result<TcpListener> {
    if let Some(port) = prefer.filter(|port| *port != 0) {
        // Asked before the bind: a wildcard probe would collide with it.
        let others = [
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ];
        if free_on(port, &others) {
            if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                return Ok(listener);
            }
        }
    }
    // Rejected ports stay bound until one is kept, so none comes back.
    let mut rejected = Vec::new();
    for _ in 0..EPHEMERAL_ATTEMPTS {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        if free_on(port, &[IpAddr::V6(Ipv6Addr::LOCALHOST)]) {
            return Ok(listener);
        }
        rejected.push(listener);
    }
    Err(io::Error::new(
        io::ErrorKind::AddrInUse,
        "every free port tried is already served over IPv6 here",
    ))
}

impl Forward {
    /// Listens on a free loopback port.
    pub fn listen() -> io::Result<Self> {
        Self::listen_on(None)
    }

    /// Listens on `prefer` when it is free here on every loopback name, else
    /// on a free port (see [`bind_forward`]). Either way `localhost` reaches
    /// only this forward on the port it gets.
    pub fn listen_on(prefer: Option<u16>) -> io::Result<Self> {
        let listener = bind_forward(prefer)?;
        let port = listener.local_addr()?.port();
        let (sender, receiver) = channel();
        let shared = Arc::new(Shared {
            connections: Mutex::new(HashMap::new()),
            events: sender,
            stopped: AtomicBool::new(false),
            next: AtomicU32::new(0),
        });
        let accepting = Arc::clone(&shared);
        thread::Builder::new()
            .name(format!("forward-{port}"))
            .spawn(move || accept(listener, accepting))?;
        Ok(Self {
            port,
            shared,
            events: Mutex::new(receiver),
        })
    }

    /// The loopback port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Waits up to `wait` for something to happen, then returns everything
    /// that has: empty when nothing did, or once the forward stopped.
    pub fn next_events(&self, wait: Duration) -> Vec<Event> {
        let receiver = self.events.lock().unwrap_or_else(|p| p.into_inner());
        let mut events = Vec::new();
        match receiver.recv_timeout(wait) {
            Ok(event) => events.push(event),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return events,
        }
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }

    /// Writes the server's bytes to a connection.
    pub fn write(&self, connection: u32, data: &[u8]) -> io::Result<()> {
        let stream = self.stream(connection)?;
        (&*stream).write_all(data)
    }

    /// The app has taken `total` bytes from this connection so far; its
    /// reader may run up to [`WINDOW`] past that.
    pub fn credit(&self, connection: u32, total: u64) {
        let credit = self
            .shared
            .lock()
            .get(&connection)
            .map(|entry| Arc::clone(&entry.credit));
        if let Some(credit) = credit {
            let mut current = credit.total.lock().unwrap_or_else(|p| p.into_inner());
            if total > *current {
                *current = total;
                credit.changed.notify_all();
            }
        }
    }

    /// The server will send nothing more: the browser reads its end.
    pub fn eof(&self, connection: u32) {
        if let Ok(stream) = self.stream(connection) {
            let _ = stream.shutdown(Shutdown::Write);
        }
    }

    /// Ends a connection. Its reader reports nothing more.
    pub fn close(&self, connection: u32) {
        let entry = self.shared.lock().remove(&connection);
        if let Some(entry) = entry {
            end(&entry);
        }
    }

    /// Stops listening and ends every connection.
    pub fn stop(&self) {
        if self.shared.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        // The accept loop is blocked in `accept`; a connection wakes it.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_secs(1),
        );
        let connections: Vec<Connection> = self.shared.lock().drain().map(|(_, c)| c).collect();
        for entry in &connections {
            end(entry);
        }
    }

    /// How many connections are open.
    pub fn connection_count(&self) -> usize {
        self.shared.lock().len()
    }

    /// The connection's shared handle: no descriptor is duplicated per
    /// call, so a busy page costs one per connection (ADR-205).
    fn stream(&self, connection: u32) -> io::Result<Arc<TcpStream>> {
        self.shared
            .lock()
            .get(&connection)
            .map(|entry| Arc::clone(&entry.stream))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "that connection is closed"))
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.stop();
    }
}

fn end(entry: &Connection) {
    entry.closed.store(true, Ordering::SeqCst);
    let _ = entry.stream.shutdown(Shutdown::Both);
    // A reader waiting for credit wakes and sees it closed.
    let _guard = entry.credit.total.lock().unwrap_or_else(|p| p.into_inner());
    entry.credit.changed.notify_all();
}

/// The longest the accept loop waits after an error.
const MAX_BACKOFF: Duration = Duration::from_secs(1);

/// The wait after an error, doubling from 10 ms to [`MAX_BACKOFF`].
fn next_backoff(last: Duration) -> Duration {
    if last.is_zero() {
        Duration::from_millis(10)
    } else {
        (last * 2).min(MAX_BACKOFF)
    }
}

/// Whether an `accept` error means the listener itself is gone, rather than
/// a passing shortage (out of descriptors, a connection reset in the queue).
/// iOS reclaims a backgrounded app's sockets, and what `accept` then says
/// varies; each of these leaves nothing to accept on.
fn listener_gone(error: &io::Error) -> bool {
    #[cfg(unix)]
    const GONE: &[i32] = &[
        9,  // EBADF
        22, // EINVAL: not listening any more
        #[cfg(any(target_os = "linux", target_os = "android"))]
        88, // ENOTSOCK
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        38, // ENOTSOCK
        #[cfg(any(target_os = "linux", target_os = "android"))]
        107, // ENOTCONN
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        57, // ENOTCONN
    ];
    #[cfg(windows)]
    // WSAEBADF, WSAEINVAL, WSAENOTSOCK, WSAENOTCONN
    const GONE: &[i32] = &[10009, 10022, 10038, 10057];
    #[cfg(not(any(unix, windows)))]
    const GONE: &[i32] = &[];
    error
        .raw_os_error()
        .is_some_and(|code| GONE.contains(&code))
}

fn accept(listener: TcpListener, shared: Arc<Shared>) {
    accept_with(
        || listener.accept().map(|(stream, _)| stream),
        &shared,
        thread::sleep,
    );
}

/// The accept loop over `next`, waiting with `sleep` after an error.
fn accept_with(
    mut next: impl FnMut() -> io::Result<TcpStream>,
    shared: &Arc<Shared>,
    mut sleep: impl FnMut(Duration),
) {
    let mut backoff = Duration::ZERO;
    loop {
        let accepted = next();
        if shared.stopped.load(Ordering::SeqCst) {
            return;
        }
        let stream = match accepted {
            Ok(stream) => {
                backoff = Duration::ZERO;
                stream
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if listener_gone(&error) => {
                let _ = shared
                    .events
                    .send(Event::ListenerLost(Some(error.to_string())));
                return;
            }
            Err(_) => {
                backoff = next_backoff(backoff);
                sleep(backoff);
                continue;
            }
        };
        if shared.lock().len() >= MAX_CONNECTIONS || !owner::same_user(&stream) {
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let _ = stream.set_nodelay(true);
        let stream = Arc::new(stream);
        let reader = Arc::clone(&stream);
        let id = shared.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let credit = Arc::new(Credit {
            total: Mutex::new(0),
            changed: Condvar::new(),
        });
        let closed = Arc::new(AtomicBool::new(false));
        shared.lock().insert(
            id,
            Connection {
                stream,
                credit: Arc::clone(&credit),
                closed: Arc::clone(&closed),
            },
        );
        if shared.events.send(Event::Opened(id)).is_err() {
            return;
        }
        let reading = Arc::clone(shared);
        let spawned = thread::Builder::new()
            .name(format!("forward-conn-{id}"))
            .spawn(move || read(id, reader, credit, closed, reading));
        if spawned.is_err() {
            if let Some(entry) = shared.lock().remove(&id) {
                end(&entry);
            }
            let _ = shared.events.send(Event::Closed(
                id,
                Some("no thread for the connection".into()),
            ));
        }
    }
}

fn read(
    id: u32,
    stream: Arc<TcpStream>,
    credit: Arc<Credit>,
    closed: Arc<AtomicBool>,
    shared: Arc<Shared>,
) {
    let mut sent: u64 = 0;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let room = {
            let mut total = credit.total.lock().unwrap_or_else(|p| p.into_inner());
            while sent.saturating_sub(*total) >= WINDOW && !closed.load(Ordering::SeqCst) {
                total = credit
                    .changed
                    .wait(total)
                    .unwrap_or_else(|p| p.into_inner());
            }
            WINDOW - sent.saturating_sub(*total)
        };
        if closed.load(Ordering::SeqCst) {
            return;
        }
        let want = (room as usize).min(CHUNK);
        match (&*stream).read(&mut buffer[..want]) {
            Ok(0) => {
                if !closed.load(Ordering::SeqCst) {
                    let _ = shared.events.send(Event::Eof(id));
                }
                return;
            }
            Ok(read) => {
                sent += read as u64;
                if shared
                    .events
                    .send(Event::Data(id, buffer[..read].to_vec()))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                if !closed.load(Ordering::SeqCst) {
                    shared.lock().remove(&id);
                    let _ = shared
                        .events
                        .send(Event::Closed(id, Some(error.to_string())));
                }
                return;
            }
        }
    }
}

/// Who a loopback connection comes from. Another user's process on this
/// machine could otherwise reach the remote dev server with this user's
/// access (t3code #41988).
mod owner {
    use std::net::{IpAddr, SocketAddr, TcpStream};

    /// The `uid` of the `/proc/net/tcp{,6}` row whose local address is
    /// `local` and whose remote address is `remote`.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn uid_of(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u32> {
        table.lines().skip(1).find_map(|line| {
            let mut fields = line.split_whitespace();
            let _slot = fields.next()?;
            let row_local = address(fields.next()?)?;
            let row_remote = address(fields.next()?)?;
            if row_local != local || row_remote != remote {
                return None;
            }
            // st, tx_queue:rx_queue, tr:tm->when, retrnsmt, then uid.
            fields.nth(4)?.parse().ok()
        })
    }

    /// A `/proc/net/tcp` address: the IP as the kernel's words in this
    /// machine's byte order, then the port in hex.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    fn address(text: &str) -> Option<SocketAddr> {
        let (ip, port) = text.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok()?;
        let words: Vec<u32> = (0..ip.len() / 8)
            .map(|index| u32::from_str_radix(ip.get(index * 8..index * 8 + 8)?, 16).ok())
            .collect::<Option<_>>()?;
        let ip = match words.as_slice() {
            [word] => IpAddr::from(word.to_ne_bytes()),
            [a, b, c, d] => {
                let mut bytes = [0u8; 16];
                for (index, word) in [a, b, c, d].iter().enumerate() {
                    bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_ne_bytes());
                }
                IpAddr::from(bytes)
            }
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    }

    /// Whether the peer of an accepted connection runs as this user. Only a
    /// row that names another user refuses: a table this process cannot read
    /// says nothing.
    #[cfg(target_os = "linux")]
    pub(crate) fn same_user(stream: &TcpStream) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let (Ok(peer), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
            return false;
        };
        let Ok(me) = std::fs::metadata("/proc/self").map(|meta| meta.uid()) else {
            return true;
        };
        let table = if peer.is_ipv4() {
            "/proc/net/tcp"
        } else {
            "/proc/net/tcp6"
        };
        match std::fs::read_to_string(table) {
            Ok(rows) => peer_is(&rows, peer, ours, me),
            Err(_) => true,
        }
    }

    /// Whether `table` says the peer at `peer`, connected to us at `ours`,
    /// runs as `me`. The peer's own row is the one whose local end is `peer`;
    /// a table without it says nothing.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn peer_is(table: &str, peer: SocketAddr, ours: SocketAddr, me: u32) -> bool {
        uid_of(table, peer, ours).is_none_or(|uid| uid == me)
    }

    /// Elsewhere the OS gives no cheap owner lookup; see ADR-205.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn same_user(_stream: &TcpStream) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn connect(forward: &Forward) -> TcpStream {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port())).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream
    }

    /// Collects events until `done` says enough.
    fn events_until(forward: &Forward, mut done: impl FnMut(&[Event]) -> bool) -> Vec<Event> {
        let mut all = Vec::new();
        let deadline = std::time::Instant::now() + WAIT;
        while !done(&all) {
            assert!(
                std::time::Instant::now() < deadline,
                "events so far: {all:?}"
            );
            all.extend(forward.next_events(Duration::from_millis(200)));
        }
        all
    }

    fn data_of(events: &[Event], id: u32) -> Vec<u8> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Data(conn, bytes) if *conn == id => Some(bytes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn the_constants_match_the_tunnel() {
        assert_eq!(WINDOW, rein_protocol::TUNNEL_WINDOW);
        assert_eq!(CHUNK, rein_protocol::TUNNEL_CHUNK);
    }

    #[test]
    fn it_listens_on_loopback_only() {
        let forward = Forward::listen().unwrap();
        assert_ne!(forward.port(), 0);
        // Not reachable on the wildcard address under another interface: the
        // socket is bound to 127.0.0.1 itself.
        let bound = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port()))
            .unwrap()
            .peer_addr()
            .unwrap();
        assert!(bound.ip().is_loopback());
    }

    #[test]
    fn bytes_cross_both_ways() {
        let forward = Forward::listen().unwrap();
        let mut browser = connect(&forward);
        browser.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        let events = events_until(&forward, |events| {
            data_of(events, 1).len() == 18 && events.contains(&Event::Opened(1))
        });
        assert_eq!(events[0], Event::Opened(1));
        forward.write(1, b"HTTP/1.1 200 OK\r\n\r\nhi").unwrap();
        forward.eof(1);
        let mut answer = Vec::new();
        browser.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, b"HTTP/1.1 200 OK\r\n\r\nhi");
        drop(browser);
        let events = events_until(&forward, |events| events.contains(&Event::Eof(1)));
        assert!(events.contains(&Event::Eof(1)));
    }

    /// Android's IPC turns the app's `Uint8Array` into a JSON array of
    /// numbers; a binary answer must reach the browser byte for byte.
    #[test]
    fn a_binary_answer_sent_as_a_json_array_reaches_the_browser_intact() {
        let answer: Vec<u8> = (0..=255u8).chain((0..=255u8).rev()).collect();
        // What `serde_json::Value::as_u64` yields for each array item.
        let numbers: Vec<Option<u64>> = answer.iter().map(|&byte| Some(u64::from(byte))).collect();
        let decoded = bytes_from_json_array(numbers.into_iter()).unwrap();
        assert_eq!(decoded, answer);

        let forward = Forward::listen().unwrap();
        let mut browser = connect(&forward);
        events_until(&forward, |events| events.contains(&Event::Opened(1)));
        forward.write(1, &decoded).unwrap();
        forward.eof(1);
        let mut received = Vec::new();
        browser.read_to_end(&mut received).unwrap();
        assert_eq!(received, answer);
    }

    #[test]
    fn a_json_body_that_is_not_bytes_or_too_long_is_refused() {
        let refuse = |numbers: Vec<Option<u64>>| bytes_from_json_array(numbers.into_iter());
        assert!(refuse(vec![Some(1), Some(256)]).is_err());
        // A negative, fractional or non-number item.
        assert!(refuse(vec![Some(1), None]).is_err());
        assert!(refuse(vec![Some(0); MAX_WRITE + 1]).is_err());
        assert_eq!(refuse(Vec::new()).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn a_base64_body_decodes_with_or_without_padding() {
        assert_eq!(bytes_from_base64("AAEC/w==").unwrap(), [0, 1, 2, 255]);
        assert_eq!(bytes_from_base64("AAEC/w").unwrap(), [0, 1, 2, 255]);
        assert_eq!(bytes_from_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(bytes_from_base64("").unwrap(), Vec::<u8>::new());
        assert!(bytes_from_base64("a").is_err());
        assert!(bytes_from_base64("a*bc").is_err());
        assert!(bytes_from_base64(&"A".repeat(MAX_WRITE / 3 * 4 + 8)).is_err());
    }

    #[test]
    fn a_connection_waits_for_credit_past_one_window() {
        let forward = Forward::listen().unwrap();
        let mut browser = connect(&forward);
        let body = vec![7u8; WINDOW as usize * 2];
        let writer = thread::spawn(move || {
            browser.write_all(&body).unwrap();
            browser
        });
        let events = events_until(&forward, |events| data_of(events, 1).len() as u64 >= WINDOW);
        // Nothing past the window until the app credits it.
        thread::sleep(Duration::from_millis(200));
        let more = forward.next_events(Duration::from_millis(200));
        assert_eq!(data_of(&events, 1).len() as u64, WINDOW);
        assert!(
            data_of(&more, 1).is_empty(),
            "{} more",
            data_of(&more, 1).len()
        );
        forward.credit(1, WINDOW);
        let rest = events_until(&forward, |events| data_of(events, 1).len() as u64 >= WINDOW);
        assert_eq!(data_of(&rest, 1).len() as u64, WINDOW);
        let _browser = writer.join().unwrap();
    }

    #[test]
    fn closing_a_connection_reports_nothing_and_stop_ends_everything() {
        let forward = Forward::listen().unwrap();
        let mut first = connect(&forward);
        let _second = connect(&forward);
        events_until(&forward, |events| events.len() >= 2);
        forward.close(1);
        let mut buffer = [0u8; 1];
        assert_eq!(first.read(&mut buffer).unwrap_or(0), 0);
        let after = forward.next_events(Duration::from_millis(300));
        assert!(
            !after.iter().any(|event| matches!(
                event,
                Event::Closed(1, _) | Event::Eof(1) | Event::Data(1, _)
            )),
            "{after:?}"
        );
        assert_eq!(forward.connection_count(), 1);
        forward.stop();
        assert_eq!(forward.connection_count(), 0);
        // The listener closes once its thread sees the stop.
        let deadline = std::time::Instant::now() + WAIT;
        while TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, forward.port())),
            Duration::from_millis(200),
        )
        .is_ok()
        {
            assert!(std::time::Instant::now() < deadline, "still listening");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn writing_to_a_closed_connection_fails() {
        let forward = Forward::listen().unwrap();
        assert!(forward.write(9, b"x").is_err());
    }

    #[test]
    fn events_encode_as_the_app_reads_them() {
        let bytes = encode_events(&[
            Event::Opened(1),
            Event::Data(1, b"hi".to_vec()),
            Event::Eof(1),
            Event::Closed(2, Some("reset".into())),
        ]);
        assert_eq!(
            bytes,
            [
                vec![1, 1, 0, 0, 0, 0, 0, 0, 0],
                vec![2, 1, 0, 0, 0, 2, 0, 0, 0, b'h', b'i'],
                vec![3, 1, 0, 0, 0, 0, 0, 0, 0],
                vec![4, 2, 0, 0, 0, 5, 0, 0, 0, b'r', b'e', b's', b'e', b't'],
            ]
            .concat()
        );
    }

    #[test]
    fn a_free_port_is_kept_so_localhost_means_the_same_page_here() {
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let forward = Forward::listen_on(Some(port)).unwrap();
        assert_eq!(forward.port(), port);
    }

    #[test]
    fn a_port_served_here_on_ipv4_or_ipv6_moves_the_forward_elsewhere() {
        // Taken on 127.0.0.1.
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        let forward = Forward::listen_on(Some(port)).unwrap();
        assert_ne!(forward.port(), port);
        // Taken on ::1 only: binding 127.0.0.1 would succeed, but
        // `localhost` would keep reaching the server here.
        let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else {
            eprintln!("no IPv6 loopback here; skipped");
            return;
        };
        let port = v6.local_addr().unwrap().port();
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
            eprintln!("port {port} is taken on IPv4 too; skipped");
            return;
        }
        let forward = Forward::listen_on(Some(port)).unwrap();
        assert_ne!(forward.port(), port);
        // And the port it got is not one IPv6 serves.
        assert!(free_on(forward.port(), &[IpAddr::V6(Ipv6Addr::LOCALHOST)]));
    }

    fn shared() -> (Arc<Shared>, Receiver<Event>) {
        let (sender, receiver) = channel();
        let shared = Arc::new(Shared {
            connections: Mutex::new(HashMap::new()),
            events: sender,
            stopped: AtomicBool::new(false),
            next: AtomicU32::new(0),
        });
        (shared, receiver)
    }

    #[test]
    fn accept_errors_back_off_and_a_lost_listener_is_reported() {
        let (shared, events) = shared();
        let (short, gone) = if cfg!(windows) {
            (10024, 10038)
        } else {
            (24, 9)
        };
        let mut calls = 0;
        let mut waits = Vec::new();
        accept_with(
            || {
                calls += 1;
                // Out of descriptors twelve times, then the socket is gone.
                Err(io::Error::from_raw_os_error(if calls <= 12 {
                    short
                } else {
                    gone
                }))
            },
            &shared,
            |wait| waits.push(wait),
        );
        assert_eq!(calls, 13, "the loop ends once the listener is gone");
        assert_eq!(waits.len(), 12);
        assert_eq!(waits[0], Duration::from_millis(10));
        assert_eq!(waits[1], Duration::from_millis(20));
        assert!(waits.iter().all(|wait| *wait <= MAX_BACKOFF));
        assert_eq!(*waits.last().unwrap(), MAX_BACKOFF);
        assert!(matches!(
            events.try_recv(),
            Ok(Event::ListenerLost(Some(_)))
        ));
    }

    #[test]
    fn a_lost_listener_encodes_as_kind_five() {
        assert_eq!(
            encode_events(&[Event::ListenerLost(Some("gone".into()))]),
            [vec![5, 0, 0, 0, 0, 4, 0, 0, 0], b"gone".to_vec()].concat()
        );
    }

    #[test]
    fn connections_share_one_descriptor_across_writes() {
        let forward = Forward::listen().unwrap();
        let mut browser = connect(&forward);
        events_until(&forward, |events| events.contains(&Event::Opened(1)));
        let before = forward.stream(1).unwrap();
        // The reader and the table hold it; a write borrows, never dups.
        assert_eq!(Arc::strong_count(&before), 3);
        for _ in 0..10 {
            forward.write(1, b"x").unwrap();
        }
        assert!(Arc::ptr_eq(&before, &forward.stream(1).unwrap()));
        drop(before);
        forward.eof(1);
        let mut answer = Vec::new();
        browser.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, b"xxxxxxxxxx");
    }

    #[test]
    fn proc_net_rows_name_each_connection_s_user() {
        let a = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let local = SocketAddr::from(([127, 0, 0, 1], 40000));
        let remote = SocketAddr::from(([127, 0, 0, 1], 5173));
        let table = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: {a}:9C40 {a}:1F90 01 00000000:00000000 00:00000000 00000000  1001        0 1 1\n   1: {a}:9C40 {a}:1435 01 00000000:00000000 00:00000000 00000000  1000        0 2 1\n"
        );
        assert_eq!(owner::uid_of(&table, local, remote), Some(1000));
        assert_eq!(
            owner::uid_of(&table, local, SocketAddr::from(([127, 0, 0, 1], 8080))),
            Some(1001)
        );
        assert_eq!(
            owner::uid_of(&table, local, SocketAddr::from(([127, 0, 0, 1], 1))),
            None
        );
    }

    #[test]
    fn only_a_peer_of_another_user_is_refused() {
        let word = |ip: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(ip));
        let a = word([127, 0, 0, 1]);
        // Our accepted socket (local 54001, remote 40000) is ours, uid 1000;
        // the peer's socket (local 40000, remote 54001) is uid 1001.
        let table = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: {a}:D2F1 {a}:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 1 1\n   1: {a}:9C40 {a}:D2F1 01 00000000:00000000 00:00000000 00000000  1001        0 2 1\n"
        );
        let ours = SocketAddr::from(([127, 0, 0, 1], 54001));
        let peer = SocketAddr::from(([127, 0, 0, 1], 40000));
        // The accept path's order: the peer's row, never our own.
        assert!(!owner::peer_is(&table, peer, ours, 1000));
        assert!(owner::peer_is(&table, peer, ours, 1001));
        // A peer the table does not list says nothing.
        let stranger = SocketAddr::from(([127, 0, 0, 1], 40001));
        assert!(owner::peer_is(&table, stranger, ours, 1000));
    }

    #[test]
    fn a_not_connected_listener_is_lost() {
        let (shared, events) = shared();
        let code = if cfg!(windows) {
            10057
        } else if cfg!(any(target_os = "linux", target_os = "android")) {
            107
        } else {
            57
        };
        let mut calls = 0;
        accept_with(
            || {
                calls += 1;
                Err(io::Error::from_raw_os_error(code))
            },
            &shared,
            |_| panic!("a lost listener is not waited on"),
        );
        assert_eq!(calls, 1);
        assert!(matches!(
            events.try_recv(),
            Ok(Event::ListenerLost(Some(_)))
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_connection_from_this_user_is_accepted() {
        let forward = Forward::listen().unwrap();
        let browser = connect(&forward);
        // The table names this process for both ends.
        assert!(owner::same_user(&browser));
        events_until(&forward, |events| events.contains(&Event::Opened(1)));
    }

    #[test]
    fn base64_answers_round_trip() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        for length in [0, 1, 2, 3, 4, 5, 255, 256] {
            let encoded = encode_base64(&bytes[..length]);
            assert_eq!(encoded.len() % 4, 0);
            assert_eq!(bytes_from_base64(&encoded).unwrap(), &bytes[..length]);
        }
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
    }
}
