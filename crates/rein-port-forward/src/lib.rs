//! A loopback listener that hands each connection to the app (ADR-158).
//!
//! The desktop and phone shells forward a dev server on another computer to
//! this device: the shell listens on `127.0.0.1`, on the server's own port
//! when nothing here serves it (ADR-205), and the app
//! carries each accepted connection's bytes through a preview tunnel to the
//! computer that runs the server. This crate is the shell's half, with no
//! async runtime and no dependency beyond the OS bindings of the owner check,
//! so both shells and this workspace's tests use the same code.
//!
//! The app reads [`Event`]s with [`Forward::next_events`] (a long poll), and
//! answers with [`Forward::write`], [`Forward::credit`], [`Forward::eof`] and
//! [`Forward::close`]. A connection's reader sends at most [`WINDOW`] bytes
//! the app has not credited, so a slow tunnel slows the browser instead of
//! filling memory.
//!
//! The accept loop backs off on errors instead of spinning, and reports
//! [`Event::ListenerLost`] when its listener is gone (an OS that reclaims a
//! suspended app's sockets), so the app can make a new one. A connection
//! from another user's process is refused on Linux, macOS and Windows
//! (see `owner`).
//!
//! [`Forward::socks`] is the same listener speaking SOCKS5 (ADR-216): the
//! desktop's browser tabs of a thread on another computer use it as their
//! proxy for loopback names, so a page keeps its `localhost:<port>` origin.
//! Each connection first names where it goes. Only a loopback name or
//! address is heard ([`Event::Connect`]); anything else is refused here,
//! without a lookup, and the app answers each request with
//! [`Forward::answer`] once its tunnel is open or refused.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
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
    /// A SOCKS connection asks for this loopback port ([`Forward::socks`]);
    /// it waits for [`Forward::answer`].
    Connect(u32, u16),
}

impl Event {
    fn tag(&self) -> u8 {
        match self {
            Self::Opened(_) => 1,
            Self::Data(..) => 2,
            Self::Eof(_) => 3,
            Self::Closed(..) => 4,
            Self::ListenerLost(_) => 5,
            Self::Connect(..) => 6,
        }
    }

    fn connection(&self) -> u32 {
        match self {
            Self::Opened(id)
            | Self::Data(id, _)
            | Self::Eof(id)
            | Self::Closed(id, _)
            | Self::Connect(id, _) => *id,
            Self::ListenerLost(_) => 0,
        }
    }

    fn payload(&self) -> Cow<'_, [u8]> {
        match self {
            Self::Data(_, bytes) => Cow::Borrowed(bytes),
            Self::Closed(_, Some(message)) | Self::ListenerLost(Some(message)) => {
                Cow::Borrowed(message.as_bytes())
            }
            Self::Connect(_, port) => Cow::Owned(port.to_le_bytes().to_vec()),
            Self::Opened(_) | Self::Eof(_) | Self::Closed(_, None) | Self::ListenerLost(None) => {
                Cow::Borrowed(&[])
            }
        }
    }
}

/// Encodes events for the app: per event a kind byte (1 opened, 2 data,
/// 3 eof, 4 closed, 5 listener lost, 6 a SOCKS request), the connection id
/// (0 for a lost listener) and the payload length as little-endian `u32`s,
/// then the payload (data, a closed or lost message, or a requested port as
/// a little-endian `u16`). An app older than kind 5 stops reading at it,
/// which loses nothing: nothing follows it. Kind 6 comes only from a SOCKS
/// listener, which only a newer app asks for.
pub fn encode_events(events: &[Event]) -> Vec<u8> {
    let mut out = Vec::new();
    for event in events {
        let payload = event.payload();
        out.reserve(9 + payload.len());
        out.push(event.tag());
        out.extend_from_slice(&event.connection().to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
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
    /// A SOCKS request the app has not answered yet.
    asking: AtomicBool,
}

/// What a listener speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Every connection is the one dev server's ([`Forward::listen_on`]).
    Plain,
    /// Every connection first names a loopback port ([`Forward::socks`]).
    Socks,
}

/// What reached a SOCKS listener when it was asked for its own port, the
/// shell's check that a webview really sends loopback traffic to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// A SOCKS request for the listener's own port, naming this host.
    Proxied(String),
    /// A connection that did not speak SOCKS at all: a page that reached the
    /// listener directly, past its proxy.
    Direct,
}

/// Probe results kept until read; older ones go first.
const MAX_PROBES: usize = 8;

struct Shared {
    connections: Mutex<HashMap<u32, Connection>>,
    /// Where events go: replaced by [`Forward::reset`], which ends a long
    /// poll still waiting on the channel before.
    events: Mutex<Sender<Event>>,
    stopped: AtomicBool,
    next: AtomicU32,
    mode: Mode,
    /// The listener's own port.
    port: u16,
    /// Connections accepted and not yet in `connections` (the owner check,
    /// a SOCKS greeting), counted against [`MAX_CONNECTIONS`].
    arriving: AtomicUsize,
    probes: Mutex<VecDeque<Probe>>,
    probed: Condvar,
    /// The shell is probing this SOCKS listener ([`Forward::probing`]): only
    /// then is a request for its own port a [`Probe`].
    probing: AtomicBool,
    /// The accept loop reported [`Event::ListenerLost`] and ended.
    lost: AtomicBool,
}

impl Shared {
    fn new(events: Sender<Event>, mode: Mode, port: u16) -> Self {
        Self {
            connections: Mutex::new(HashMap::new()),
            events: Mutex::new(events),
            stopped: AtomicBool::new(false),
            next: AtomicU32::new(0),
            mode,
            port,
            arriving: AtomicUsize::new(0),
            probes: Mutex::new(VecDeque::new()),
            probed: Condvar::new(),
            probing: AtomicBool::new(false),
            lost: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Connection>> {
        self.connections.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Sends an event; false once nobody can hear it.
    fn emit(&self, event: Event) -> bool {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(event)
            .is_ok()
    }

    fn note_probe(&self, probe: Probe) {
        let mut probes = self.probes.lock().unwrap_or_else(|p| p.into_inner());
        if probes.len() >= MAX_PROBES {
            probes.pop_front();
        }
        probes.push_back(probe);
        self.probed.notify_all();
    }
}

/// One loopback listener and its connections. Dropping it stops it.
pub struct Forward {
    port: u16,
    shared: Arc<Shared>,
    /// The receiving end of `shared.events`, swapped with it by a reset.
    events: Mutex<Arc<Mutex<Receiver<Event>>>>,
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
        Self::start(bind_forward(prefer)?, Mode::Plain)
    }

    /// A SOCKS5 listener on a free `127.0.0.1` port (ADR-216). A client
    /// that offers no-authentication and asks to CONNECT to a loopback name
    /// or address (`localhost`, `*.localhost`, 127/8, `::1`, and `0.0.0.0`
    /// or `::`, which mean `localhost` here) is reported as
    /// [`Event::Connect`] and waits for [`Forward::answer`]. Every other
    /// request is refused at once: another command, another host (a DNS
    /// name is never looked up, so one that resolves to loopback is refused
    /// too), or port 0. While the shell probes it ([`Forward::probing`]), a
    /// request for the listener's own port is a [`Probe`] and is refused
    /// after it is noted; otherwise that port is routed like any other.
    pub fn socks() -> io::Result<Self> {
        Self::socks_on(0)
    }

    /// [`Forward::socks`] on `127.0.0.1:<port>` exactly (0 for a free port):
    /// a listener made again on the port a webview's proxy already names.
    pub fn socks_on(port: u16) -> io::Result<Self> {
        Self::start(TcpListener::bind((Ipv4Addr::LOCALHOST, port))?, Mode::Socks)
    }

    fn start(listener: TcpListener, mode: Mode) -> io::Result<Self> {
        let port = listener.local_addr()?.port();
        let (sender, receiver) = channel();
        let shared = Arc::new(Shared::new(sender, mode, port));
        let accepting = Arc::clone(&shared);
        thread::Builder::new()
            .name(format!("forward-{port}"))
            .spawn(move || accept(listener, accepting))?;
        Ok(Self {
            port,
            shared,
            events: Mutex::new(Arc::new(Mutex::new(receiver))),
        })
    }

    /// The loopback port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether it is a SOCKS listener ([`Forward::socks`]).
    pub fn is_socks(&self) -> bool {
        self.shared.mode == Mode::Socks
    }

    /// Whether it still accepts connections: not stopped, and its listener
    /// not lost ([`Event::ListenerLost`]).
    pub fn is_listening(&self) -> bool {
        !self.shared.stopped.load(Ordering::SeqCst) && !self.shared.lost.load(Ordering::SeqCst)
    }

    /// Starts or ends the shell's probe of this SOCKS listener, forgetting
    /// probe results heard so far. Only while it runs is a request for the
    /// listener's own port, or a connection that does not speak SOCKS, a
    /// [`Probe`]; at any other time a request for that port is an ordinary
    /// [`Event::Connect`] (a listed server may use the same number on the
    /// thread's computer), and a connection that does not speak SOCKS is
    /// refused.
    pub fn probing(&self, on: bool) {
        self.shared.probing.store(on, Ordering::SeqCst);
        self.clear_probes();
    }

    /// Waits up to `wait` for something to happen, then returns everything
    /// that has: empty when nothing did, once the forward stopped, or once a
    /// [`Forward::reset`] made a new channel.
    pub fn next_events(&self, wait: Duration) -> Vec<Event> {
        let current = Arc::clone(&self.events.lock().unwrap_or_else(|p| p.into_inner()));
        let receiver = current.lock().unwrap_or_else(|p| p.into_inner());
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

    /// Writes the server's bytes to a connection. A SOCKS request must be
    /// answered first: the client reads the reply before any page bytes.
    pub fn write(&self, connection: u32, data: &[u8]) -> io::Result<()> {
        let stream = {
            let table = self.shared.lock();
            let entry = table.get(&connection).ok_or_else(closed_connection)?;
            if entry.asking.load(Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "that connection's request is not answered yet",
                ));
            }
            Arc::clone(&entry.stream)
        };
        (&*stream).write_all(data)
    }

    /// Answers a SOCKS request ([`Event::Connect`]): `granted` once the
    /// tunnel to its port is open, so the page's bytes may flow; otherwise
    /// the client hears the request is not allowed and the connection ends.
    pub fn answer(&self, connection: u32, granted: bool) -> io::Result<()> {
        let stream = {
            let table = self.shared.lock();
            let entry = table.get(&connection).ok_or_else(closed_connection)?;
            if !entry.asking.swap(false, Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "that connection has no request to answer",
                ));
            }
            Arc::clone(&entry.stream)
        };
        let code = if granted {
            socks::SUCCEEDED
        } else {
            socks::NOT_ALLOWED
        };
        let written = (&*stream).write_all(&socks::reply(code));
        if !granted || written.is_err() {
            self.close(connection);
        }
        written
    }

    /// Ends every connection and starts a new event channel, keeping the
    /// listener and its port: a SOCKS listener outlives the page that used
    /// it, because a webview's proxy port is fixed when it is made. A long
    /// poll still waiting on the old channel (a page that reloaded) returns
    /// at once, so nothing meant for the next page is lost to it.
    pub fn reset(&self) {
        let connections: Vec<Connection> = self.shared.lock().drain().map(|(_, c)| c).collect();
        for entry in &connections {
            end(entry);
        }
        let (sender, receiver) = channel();
        *self.events.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(Mutex::new(receiver));
        // The old sender is dropped here, which wakes a poll on the old channel.
        *self.shared.events.lock().unwrap_or_else(|p| p.into_inner()) = sender;
        self.clear_probes();
    }

    /// Forgets probe results heard so far.
    pub fn clear_probes(&self) {
        self.shared
            .probes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// The oldest probe result not read yet, waiting up to `wait` for one.
    pub fn wait_probe(&self, wait: Duration) -> Option<Probe> {
        let probes = self.shared.probes.lock().unwrap_or_else(|p| p.into_inner());
        let (mut probes, _) = self
            .shared
            .probed
            .wait_timeout_while(probes, wait, |probes| probes.is_empty())
            .unwrap_or_else(|p| p.into_inner());
        probes.pop_front()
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
            .ok_or_else(closed_connection)
    }
}

fn closed_connection() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "that connection is closed")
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
                shared.lost.store(true, Ordering::SeqCst);
                shared.emit(Event::ListenerLost(Some(error.to_string())));
                return;
            }
            Err(_) => {
                backoff = next_backoff(backoff);
                sleep(backoff);
                continue;
            }
        };
        let busy = shared.lock().len() + shared.arriving.load(Ordering::SeqCst);
        if busy >= MAX_CONNECTIONS {
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let id = shared.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        shared.arriving.fetch_add(1, Ordering::SeqCst);
        let serving = Arc::clone(shared);
        // A connection that gets no thread is dropped with the closure, which
        // closes it; nothing was reported about it yet.
        if thread::Builder::new()
            .name(format!("forward-conn-{id}"))
            .spawn(move || serve(id, stream, serving))
            .is_err()
        {
            shared.arriving.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Counts a connection as arriving until it is in the table or turned away.
struct Arriving<'a>(&'a Shared);

impl Drop for Arriving<'_> {
    fn drop(&mut self) {
        self.0.arriving.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One accepted connection, on its own thread: the owner check (a lookup
/// that may take a moment on macOS, so never on the accept loop), a SOCKS
/// listener's greeting and request, then its reader.
fn serve(id: u32, stream: TcpStream, shared: Arc<Shared>) {
    let arriving = Arriving(&shared);
    if !owner::same_user(&stream) {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let _ = stream.set_nodelay(true);
    let asked = match shared.mode {
        Mode::Plain => None,
        Mode::Socks => {
            let _ = stream.set_read_timeout(Some(socks::GREETING_WAIT));
            let own = shared.probing.load(Ordering::SeqCst).then_some(shared.port);
            match socks::handshake(&mut &stream, own) {
                socks::Handshake::Connect(port) => {
                    let _ = stream.set_read_timeout(None);
                    Some(port)
                }
                socks::Handshake::Probe(probe) => {
                    shared.note_probe(probe);
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
                socks::Handshake::Refused => {
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
            }
        }
    };
    let stream = Arc::new(stream);
    let credit = Arc::new(Credit {
        total: Mutex::new(0),
        changed: Condvar::new(),
    });
    let closed = Arc::new(AtomicBool::new(false));
    {
        let mut table = shared.lock();
        if shared.stopped.load(Ordering::SeqCst) {
            drop(table);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        table.insert(
            id,
            Connection {
                stream: Arc::clone(&stream),
                credit: Arc::clone(&credit),
                closed: Arc::clone(&closed),
                asking: AtomicBool::new(asked.is_some()),
            },
        );
    }
    drop(arriving);
    let event = match asked {
        None => Event::Opened(id),
        Some(port) => Event::Connect(id, port),
    };
    if shared.emit(event) {
        read(id, stream, credit, closed, shared);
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
                    shared.emit(Event::Eof(id));
                }
                return;
            }
            Ok(read) => {
                sent += read as u64;
                if !shared.emit(Event::Data(id, buffer[..read].to_vec())) {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                if !closed.load(Ordering::SeqCst) {
                    shared.lock().remove(&id);
                    shared.emit(Event::Closed(id, Some(error.to_string())));
                }
                return;
            }
        }
    }
}

/// The SOCKS5 greeting and request (RFC 1928), as much of it as a webview's
/// proxy client uses: no authentication, CONNECT only.
mod socks {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    use super::Probe;

    /// How long a client may take to greet and ask.
    pub(crate) const GREETING_WAIT: Duration = Duration::from_secs(10);

    pub(crate) const SUCCEEDED: u8 = 0;
    /// "Connection not allowed by ruleset".
    pub(crate) const NOT_ALLOWED: u8 = 2;
    const COMMAND_NOT_SUPPORTED: u8 = 7;
    const ADDRESS_NOT_SUPPORTED: u8 = 8;
    const NO_AUTHENTICATION: u8 = 0;
    const NO_ACCEPTABLE_METHOD: u8 = 0xff;
    const CONNECT: u8 = 1;

    /// A reply with no bound address (a page never reads one).
    pub(crate) fn reply(code: u8) -> [u8; 10] {
        [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
    }

    /// How a connection's greeting and request went.
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Handshake {
        /// It asks for this loopback port; the app answers.
        Connect(u16),
        /// The shell's own probe (see [`Probe`]); it was refused.
        Probe(Probe),
        /// Refused (and told why, when it got that far).
        Refused,
    }

    /// Where a request goes, as the client named it.
    enum Destination {
        V4(Ipv4Addr),
        V6(Ipv6Addr),
        Name(Vec<u8>),
    }

    fn loopback_v4(ip: Ipv4Addr) -> bool {
        // 0.0.0.0 means "this machine" in a URL: the thread's localhost.
        ip.is_loopback() || ip.is_unspecified()
    }

    fn loopback_v6(ip: Ipv6Addr) -> bool {
        ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(loopback_v4)
    }

    /// The destination's host when it is a loopback name or address, else
    /// none. Webviews send IP literals as names too, sometimes with a
    /// trailing dot. Names are never looked up: `localhost`, `*.localhost`
    /// and loopback literals are the only names heard, so a DNS name that
    /// resolves to loopback (or anywhere else) is refused.
    fn loopback_host(destination: &Destination) -> Option<String> {
        match destination {
            Destination::V4(ip) => loopback_v4(*ip).then(|| ip.to_string()),
            Destination::V6(ip) => loopback_v6(*ip).then(|| ip.to_string()),
            Destination::Name(bytes) => {
                let name = std::str::from_utf8(bytes).ok()?;
                if !name.is_ascii() {
                    return None;
                }
                let name = name.to_ascii_lowercase();
                let name = name.trim_end_matches('.');
                let bare = name
                    .strip_prefix('[')
                    .and_then(|inner| inner.strip_suffix(']'))
                    .unwrap_or(name);
                let loopback = bare == "localhost"
                    || (bare.ends_with(".localhost") && !bare.starts_with('.'))
                    || bare.parse::<Ipv4Addr>().is_ok_and(loopback_v4)
                    || bare.parse::<Ipv6Addr>().is_ok_and(loopback_v6);
                loopback.then(|| bare.to_owned())
            }
        }
    }

    fn read_bytes(stream: &mut impl Read, count: usize) -> Option<Vec<u8>> {
        let mut bytes = vec![0u8; count];
        stream.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    /// Reads the greeting and the request, answering everything but a
    /// granted CONNECT. Reads exactly what the protocol says, so bytes a
    /// client sends right after its request stay for the reader.
    /// `probe_port` is the listener's own port while the shell probes it
    /// (see [`Probe`]), else none.
    pub(crate) fn handshake(
        stream: &mut (impl Read + Write),
        probe_port: Option<u16>,
    ) -> Handshake {
        let Some(head) = read_bytes(stream, 2) else {
            return Handshake::Refused;
        };
        if head[0] != 5 {
            // Not SOCKS5 at all: during a probe, a page that loaded the
            // listener itself, past its proxy.
            return if probe_port.is_some() {
                Handshake::Probe(Probe::Direct)
            } else {
                Handshake::Refused
            };
        }
        let Some(methods) = read_bytes(stream, usize::from(head[1])) else {
            return Handshake::Refused;
        };
        if !methods.contains(&NO_AUTHENTICATION) {
            let _ = stream.write_all(&[5, NO_ACCEPTABLE_METHOD]);
            return Handshake::Refused;
        }
        if stream.write_all(&[5, NO_AUTHENTICATION]).is_err() {
            return Handshake::Refused;
        }
        let Some(request) = read_bytes(stream, 4) else {
            return Handshake::Refused;
        };
        if request[0] != 5 {
            return Handshake::Refused;
        }
        let destination = match request[3] {
            1 => match read_bytes(stream, 4) {
                Some(bytes) => {
                    Destination::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
                }
                None => return Handshake::Refused,
            },
            4 => match read_bytes(stream, 16).and_then(|bytes| <[u8; 16]>::try_from(bytes).ok()) {
                Some(bytes) => Destination::V6(Ipv6Addr::from(bytes)),
                None => return Handshake::Refused,
            },
            3 => {
                let Some(length) = read_bytes(stream, 1) else {
                    return Handshake::Refused;
                };
                match read_bytes(stream, usize::from(length[0])) {
                    Some(name) => Destination::Name(name),
                    None => return Handshake::Refused,
                }
            }
            _ => {
                let _ = stream.write_all(&reply(ADDRESS_NOT_SUPPORTED));
                return Handshake::Refused;
            }
        };
        let Some(port) = read_bytes(stream, 2) else {
            return Handshake::Refused;
        };
        let port = u16::from_be_bytes([port[0], port[1]]);
        if request[1] != CONNECT {
            let _ = stream.write_all(&reply(COMMAND_NOT_SUPPORTED));
            return Handshake::Refused;
        }
        let Some(host) = loopback_host(&destination) else {
            let _ = stream.write_all(&reply(NOT_ALLOWED));
            return Handshake::Refused;
        };
        if port == 0 {
            let _ = stream.write_all(&reply(NOT_ALLOWED));
            return Handshake::Refused;
        }
        if probe_port == Some(port) {
            let _ = stream.write_all(&reply(NOT_ALLOWED));
            return Handshake::Probe(Probe::Proxied(host));
        }
        Handshake::Connect(port)
    }
}

/// Who a loopback connection comes from. Neither a webview's SOCKS client
/// nor a browser on a plain forward can authenticate, so another user's
/// process on this machine could otherwise reach the remote dev server with
/// this user's access (t3code #39393, #41988). Linux reads `/proc/net/tcp`,
/// macOS asks `lsof`, and Windows reads the owning process from the TCP table
/// and compares its user with ours.
///
/// The peer's own socket need not be of the listener's family: a dual-stack
/// client (an IPv6 socket dialling `::ffff:127.0.0.1`, as .NET and Java do)
/// reaches the IPv4 listener as `127.0.0.1`, but the OS lists its socket
/// among IPv6 ones as `::ffff:127.0.0.1`. So both families are searched, and
/// addresses are compared with IPv4-mapped ones read as IPv4. A peer found
/// nowhere is refused on every platform: an unknown owner is never trusted.
mod owner {
    use std::net::{IpAddr, SocketAddr, TcpStream};

    /// `address` with an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) read as
    /// the IPv4 address it carries.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", windows, test)),
        allow(dead_code)
    )]
    pub(crate) fn canonical(address: SocketAddr) -> SocketAddr {
        match address {
            SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
                Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
                None => address,
            },
            SocketAddr::V4(_) => address,
        }
    }

    /// The `uid` of the `/proc/net/tcp{,6}` row whose local address is
    /// `local` and whose remote address is `remote`, either spelled as
    /// IPv4 or IPv4-mapped IPv6.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn uid_of(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u32> {
        let (local, remote) = (canonical(local), canonical(remote));
        table.lines().skip(1).find_map(|line| {
            let mut fields = line.split_whitespace();
            let _slot = fields.next()?;
            let row_local = canonical(address(fields.next()?)?);
            let row_remote = canonical(address(fields.next()?)?);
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

    /// Whether the peer of an accepted connection runs as this user: the
    /// row of its socket, in `/proc/net/tcp` or `/proc/net/tcp6`, names this
    /// user. A peer in neither table, or tables this process cannot read,
    /// is refused.
    #[cfg(target_os = "linux")]
    pub(crate) fn same_user(stream: &TcpStream) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let (Ok(peer), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
            return false;
        };
        let Ok(me) = std::fs::metadata("/proc/self").map(|meta| meta.uid()) else {
            return false;
        };
        // The listener's own family first; a dual-stack peer is in the other.
        let tables = if canonical(peer).is_ipv4() {
            ["/proc/net/tcp", "/proc/net/tcp6"]
        } else {
            ["/proc/net/tcp6", "/proc/net/tcp"]
        };
        let rows: Vec<String> = tables
            .iter()
            .filter_map(|table| std::fs::read_to_string(table).ok())
            .collect();
        peer_is(rows.iter().map(String::as_str), peer, ours, me)
    }

    /// Whether `tables` say the peer at `peer`, connected to us at `ours`,
    /// runs as `me`. The peer's own row is the one whose local end is `peer`,
    /// in whichever table lists it; no table listing it refuses.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn peer_is<'a>(
        tables: impl IntoIterator<Item = &'a str>,
        peer: SocketAddr,
        ours: SocketAddr,
        me: u32,
    ) -> bool {
        tables
            .into_iter()
            .find_map(|table| uid_of(table, peer, ours))
            == Some(me)
    }

    /// The two ends of an lsof socket name, `<local>-><remote>`, with
    /// IPv4-mapped addresses (`[::ffff:127.0.0.1]:80`) read as IPv4.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    fn socket_ends(name: &str) -> Option<(SocketAddr, SocketAddr)> {
        let (local, remote) = name.split_once("->")?;
        Some((
            canonical(local.parse().ok()?),
            canonical(remote.parse().ok()?),
        ))
    }

    /// The uid `lsof -F un` gives for the process holding the socket whose
    /// local end is `peer` and whose remote end is `ours`, in either family.
    /// lsof prints a process as `p<pid>` then `u<uid>`, then each socket as
    /// `n<local>-><remote>`. Without root it lists this user's processes
    /// only, so another user's client has no row at all.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn lsof_owner(output: &str, peer: SocketAddr, ours: SocketAddr) -> Option<u32> {
        let wanted = (canonical(peer), canonical(ours));
        let mut owner = None;
        for line in output.lines().map(str::trim) {
            if line.starts_with('p') {
                owner = None;
            } else if let Some(uid) = line.strip_prefix('u') {
                owner = uid.parse().ok();
            } else if line
                .strip_prefix('n')
                .is_some_and(|name| socket_ends(name) == Some(wanted))
            {
                return owner;
            }
        }
        None
    }

    /// How long the macOS lookup may take before the connection is refused.
    #[cfg(target_os = "macos")]
    const LOOKUP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

    /// What `lsof` says about the TCP sockets on `port` (the peer's own),
    /// or none when it could not run or took too long. The port alone, not
    /// an address, so a dual-stack peer's IPv6 socket is listed too. `-b`
    /// skips the file-system calls that can block, and `-w` the warnings
    /// that come with it.
    #[cfg(target_os = "macos")]
    fn lsof(port: u16) -> Option<String> {
        use std::io::Read as _;
        use std::process::{Command, Stdio};

        let mut child = Command::new("/usr/sbin/lsof")
            .args(["-b", "-w", "-nP"])
            .arg(format!("-iTCP:{port}"))
            .args(["-F", "un"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            let _ = send.send(text);
        });
        let output = receive.recv_timeout(LOOKUP_WAIT).ok();
        if output.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        output
    }

    /// Whether the peer of an accepted connection runs as this user. A
    /// connection whose owner `lsof` cannot name is refused.
    #[cfg(target_os = "macos")]
    pub(crate) fn same_user(stream: &TcpStream) -> bool {
        let (Ok(peer), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
            return false;
        };
        // SAFETY: getuid has no preconditions and cannot fail.
        let me = unsafe { libc::getuid() };
        lsof(peer.port()).is_some_and(|output| lsof_owner(&output, peer, ours) == Some(me))
    }

    /// The owning process of the TCP table row whose local end is `peer`
    /// and whose remote end is `ours`, either spelled as IPv4 or
    /// IPv4-mapped IPv6 (rows as `(local, remote, pid)`).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn row_owner(
        rows: impl IntoIterator<Item = (SocketAddr, SocketAddr, u32)>,
        peer: SocketAddr,
        ours: SocketAddr,
    ) -> Option<u32> {
        let (peer, ours) = (canonical(peer), canonical(ours));
        rows.into_iter()
            .find(|(local, remote, _)| canonical(*local) == peer && canonical(*remote) == ours)
            .map(|(_, _, pid)| pid)
    }

    /// Whether the peer of an accepted connection runs as this user: its
    /// process, from the IPv4 or IPv6 TCP table, has this process's user
    /// SID. A process this user may not open (another user's) is refused,
    /// and so is a connection neither table lists.
    #[cfg(windows)]
    pub(crate) fn same_user(stream: &TcpStream) -> bool {
        let (Ok(peer), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
            return false;
        };
        // The listener's own family first; a dual-stack peer is in the other.
        let v4 = canonical(peer).is_ipv4();
        [v4, !v4]
            .into_iter()
            .filter_map(windows::connections)
            .find_map(|rows| row_owner(rows, peer, ours))
            .is_some_and(windows::runs_as_me)
    }

    #[cfg(windows)]
    mod windows {
        use std::ffi::c_void;
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, NO_ERROR,
        };
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
            MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
        };
        use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
        use windows_sys::Win32::Security::{
            EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        /// A table row's port: the low 16 bits of the field, in network order.
        fn port_of(field: u32) -> u16 {
            u16::from_be((field & 0xffff) as u16)
        }

        /// Reads one connection table into an aligned buffer, growing it
        /// while the table grows between the size query and the read.
        fn table(family: u32) -> Option<Vec<u64>> {
            let mut size: u32 = 0;
            for _ in 0..8 {
                let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
                // SAFETY: the buffer is `size` bytes or more and 8-byte
                // aligned, which covers the table's alignment; `size` is in
                // and out.
                let status = unsafe {
                    GetExtendedTcpTable(
                        buffer.as_mut_ptr().cast::<c_void>(),
                        &mut size,
                        0,
                        family,
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    )
                };
                match status {
                    NO_ERROR => return Some(buffer),
                    ERROR_INSUFFICIENT_BUFFER => continue,
                    _ => return None,
                }
            }
            None
        }

        /// Every TCP connection of one family, as `(local, remote, pid)`.
        pub(super) fn connections(v4: bool) -> Option<Vec<(SocketAddr, SocketAddr, u32)>> {
            let mut rows = Vec::new();
            if v4 {
                let buffer = table(u32::from(AF_INET))?;
                // SAFETY: a successful call wrote a MIB_TCPTABLE_OWNER_PID
                // header followed by `dwNumEntries` rows into this buffer.
                unsafe {
                    let header = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
                    let count = (*header).dwNumEntries as usize;
                    let first = std::ptr::addr_of!((*header).table).cast::<MIB_TCPROW_OWNER_PID>();
                    for index in 0..count {
                        let row = &*first.add(index);
                        let local = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes());
                        let remote = Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes());
                        rows.push((
                            SocketAddr::from((local, port_of(row.dwLocalPort))),
                            SocketAddr::from((remote, port_of(row.dwRemotePort))),
                            row.dwOwningPid,
                        ));
                    }
                }
            } else {
                let buffer = table(u32::from(AF_INET6))?;
                // SAFETY: as above, for the IPv6 table.
                unsafe {
                    let header = buffer.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
                    let count = (*header).dwNumEntries as usize;
                    let first = std::ptr::addr_of!((*header).table).cast::<MIB_TCP6ROW_OWNER_PID>();
                    for index in 0..count {
                        let row = &*first.add(index);
                        rows.push((
                            SocketAddr::from((
                                Ipv6Addr::from(row.ucLocalAddr),
                                port_of(row.dwLocalPort),
                            )),
                            SocketAddr::from((
                                Ipv6Addr::from(row.ucRemoteAddr),
                                port_of(row.dwRemotePort),
                            )),
                            row.dwOwningPid,
                        ));
                    }
                }
            }
            Some(rows)
        }

        /// The `TOKEN_USER` of a process's token, in an aligned buffer.
        fn token_user(process: HANDLE) -> Option<Vec<u64>> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: `process` is a live handle with query rights; the
            // token handle is closed below.
            if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
                return None;
            }
            let mut size: u32 = 0;
            // SAFETY: a size query with no buffer.
            unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size) };
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            // SAFETY: the buffer holds `size` bytes, 8-byte aligned.
            let read = unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    size,
                    &mut size,
                )
            };
            // SAFETY: the token handle came from OpenProcessToken.
            unsafe { CloseHandle(token) };
            (read != 0 && size > 0).then_some(buffer)
        }

        /// Whether process `pid` runs as the same user as this one.
        pub(super) fn runs_as_me(pid: u32) -> bool {
            // SAFETY: plain handle calls; the handle is closed below.
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() {
                return false;
            }
            let theirs = token_user(process);
            // SAFETY: `process` came from OpenProcess.
            unsafe { CloseHandle(process) };
            // SAFETY: the pseudo handle needs no closing.
            let mine = token_user(unsafe { GetCurrentProcess() });
            let (Some(theirs), Some(mine)) = (theirs, mine) else {
                return false;
            };
            // SAFETY: each buffer holds a TOKEN_USER whose SID points into it.
            unsafe {
                let theirs = (*theirs.as_ptr().cast::<TOKEN_USER>()).User.Sid;
                let mine = (*mine.as_ptr().cast::<TOKEN_USER>()).User.Sid;
                EqualSid(theirs, mine) != 0
            }
        }
    }

    /// Elsewhere (the phone) the OS gives no cheap owner lookup, so none is
    /// made; see ADR-205. The phone has no SOCKS listener (ADR-216).
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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
        (Arc::new(Shared::new(sender, Mode::Plain, 0)), receiver)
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
        assert!(!owner::peer_is([table.as_str()], peer, ours, 1000));
        assert!(owner::peer_is([table.as_str()], peer, ours, 1001));
        // A peer no table lists is refused, never trusted.
        let stranger = SocketAddr::from(([127, 0, 0, 1], 40001));
        assert!(!owner::peer_is([table.as_str()], stranger, ours, 1000));
        assert!(!owner::peer_is([], peer, ours, 1001));
    }

    /// `/proc/net/tcp6`'s spelling of an IPv6 address: four words, each in
    /// this machine's byte order.
    fn tcp6_word(ip: Ipv6Addr) -> String {
        ip.octets()
            .chunks(4)
            .map(|chunk| format!("{:08X}", u32::from_ne_bytes(chunk.try_into().unwrap())))
            .collect()
    }

    #[test]
    fn a_dual_stack_peer_is_found_in_the_ipv6_table() {
        // A dual-stack client dialled `::ffff:127.0.0.1:54001`: the listener
        // sees it as `127.0.0.1:40000`, but its row is in /proc/net/tcp6.
        let a = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let mapped = tcp6_word(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let header = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        // The IPv4 table has only our accepted end (and the listener).
        let tcp = format!(
            "{header}   0: {a}:D2F1 {a}:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 1 1\n"
        );
        let tcp6 = |uid: u32| {
            format!(
                "{header}   0: {mapped}:9C40 {mapped}:D2F1 01 00000000:00000000 00:00000000 00000000  {uid}        0 2 1\n"
            )
        };
        let ours = SocketAddr::from(([127, 0, 0, 1], 54001));
        let peer = SocketAddr::from(([127, 0, 0, 1], 40000));
        assert_eq!(owner::uid_of(&tcp6(1001), peer, ours), Some(1001));
        // Spelled either way, it is the same socket.
        let mapped_peer = SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 40000));
        assert_eq!(owner::uid_of(&tcp6(1001), mapped_peer, ours), Some(1001));
        let (mine, theirs) = (tcp6(1000), tcp6(1001));
        assert!(owner::peer_is(
            [tcp.as_str(), mine.as_str()],
            peer,
            ours,
            1000
        ));
        assert!(!owner::peer_is(
            [tcp.as_str(), theirs.as_str()],
            peer,
            ours,
            1000
        ));
        // Only the IPv4 table: the peer is nowhere, so it is refused.
        assert!(!owner::peer_is([tcp.as_str()], peer, ours, 1000));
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

    /// The real owner lookup of each desktop OS: `/proc/net/tcp` on Linux,
    /// `lsof` on macOS, the TCP table and process tokens on Windows.
    #[test]
    fn a_connection_from_this_user_is_accepted() {
        let forward = Forward::listen().unwrap();
        let browser = connect(&forward);
        // The table names this process for both ends.
        assert!(owner::same_user(&browser));
        events_until(&forward, |events| events.contains(&Event::Opened(1)));
    }

    /// An IPv6 socket that dials `::ffff:127.0.0.1`, as .NET and Java
    /// clients do; none on a machine without IPv6.
    fn dual_stack(port: u16) -> Option<TcpStream> {
        use socket2::{Domain, Protocol, SockAddr, Socket, Type};
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)).ok()?;
        socket.set_only_v6(false).ok()?;
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), port));
        socket.connect(&SockAddr::from(target)).ok()?;
        let stream = TcpStream::from(socket);
        stream.set_read_timeout(Some(WAIT)).unwrap();
        Some(stream)
    }

    /// A dual-stack client of this user reaches a forward: its socket is
    /// listed among IPv6 ones while the listener sees an IPv4 peer.
    #[test]
    fn a_dual_stack_connection_from_this_user_is_accepted() {
        let forward = Forward::listen().unwrap();
        let Some(mut browser) = dual_stack(forward.port()) else {
            eprintln!("no IPv6 here: nothing to check");
            return;
        };
        browser.write_all(b"GET").unwrap();
        let events = events_until(&forward, |events| !data_of(events, 1).is_empty());
        assert!(events.contains(&Event::Opened(1)), "{events:?}");
        assert_eq!(data_of(&events, 1), b"GET");
        // And through a SOCKS listener.
        let socks = Forward::socks().unwrap();
        let Some(mut client) = dual_stack(socks.port()) else {
            return;
        };
        client
            .write_all(&request(1, &name("localhost"), 5173))
            .unwrap();
        let events = events_until(&socks, |events| !events.is_empty());
        assert_eq!(events, [Event::Connect(1, 5173)]);
    }

    // SOCKS (ADR-216).

    /// A connection's bytes in, what the listener wrote out.
    struct Fake {
        input: io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Fake {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.input.read(buffer)
        }
    }

    impl Write for Fake {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn name(host: &str) -> Vec<u8> {
        [vec![3, host.len() as u8], host.as_bytes().to_vec()].concat()
    }

    fn v4(ip: [u8; 4]) -> Vec<u8> {
        [vec![1], ip.to_vec()].concat()
    }

    fn v6(ip: Ipv6Addr) -> Vec<u8> {
        [vec![4], ip.octets().to_vec()].concat()
    }

    /// A no-authentication greeting and a request with `command`.
    fn request(command: u8, destination: &[u8], port: u16) -> Vec<u8> {
        [
            vec![5, 1, 0, 5, command, 0],
            destination.to_vec(),
            port.to_be_bytes().to_vec(),
        ]
        .concat()
    }

    fn shake(input: Vec<u8>, probe_port: Option<u16>) -> (socks::Handshake, Fake) {
        let mut fake = Fake {
            input: io::Cursor::new(input),
            output: Vec::new(),
        };
        let outcome = socks::handshake(&mut fake, probe_port);
        (outcome, fake)
    }

    #[test]
    fn a_socks_request_for_a_loopback_name_is_heard() {
        for destination in [
            name("localhost"),
            name("LOCALHOST."),
            name("app.localhost"),
            name("127.0.0.1"),
            name("127.9.9.9"),
            name("[::1]"),
            name("::1"),
            name("0.0.0.0"),
            name("::"),
            v4([127, 0, 0, 1]),
            v4([127, 1, 2, 3]),
            v4([0, 0, 0, 0]),
            v6(Ipv6Addr::LOCALHOST),
            v6(Ipv6Addr::UNSPECIFIED),
            v6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        ] {
            let (outcome, fake) = shake(request(1, &destination, 5173), Some(1080));
            assert_eq!(outcome, socks::Handshake::Connect(5173), "{destination:?}");
            // Only the method choice: the reply waits for the app.
            assert_eq!(fake.output, [5, 0], "{destination:?}");
        }
    }

    #[test]
    fn a_socks_request_for_anything_else_is_refused_without_a_lookup() {
        for destination in [
            name("example.com"),
            name("localhost.example.com"),
            name("127.0.0.1.nip.io"),
            name(".localhost"),
            name("10.0.0.1"),
            name("192.168.1.10"),
            name("l\u{043e}calhost"),
            name(""),
            v4([192, 168, 1, 1]),
            v4([10, 0, 0, 5]),
            v4([8, 8, 8, 8]),
            v4([169, 254, 169, 254]),
            v6("2001:db8::1".parse().unwrap()),
            v6("fe80::1".parse().unwrap()),
            v6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped()),
        ] {
            let (outcome, fake) = shake(request(1, &destination, 5173), Some(1080));
            assert_eq!(outcome, socks::Handshake::Refused, "{destination:?}");
            assert_eq!(
                fake.output,
                [vec![5, 0], socks::reply(socks::NOT_ALLOWED).to_vec()].concat(),
                "{destination:?}"
            );
        }
        // Port 0.
        let (outcome, _) = shake(request(1, &name("localhost"), 0), Some(1080));
        assert_eq!(outcome, socks::Handshake::Refused);
    }

    #[test]
    fn socks_refuses_other_commands_addresses_and_authentication() {
        // BIND.
        let (outcome, fake) = shake(request(2, &name("localhost"), 5173), Some(1080));
        assert_eq!(outcome, socks::Handshake::Refused);
        assert_eq!(fake.output[2..], socks::reply(7));
        // An address type that does not exist.
        let (outcome, fake) = shake(vec![5, 1, 0, 5, 1, 0, 9, 1, 2, 3, 4], Some(1080));
        assert_eq!(outcome, socks::Handshake::Refused);
        assert_eq!(fake.output[2..], socks::reply(8));
        // Only username/password offered: no auth is ever bypassed.
        let (outcome, fake) = shake(vec![5, 1, 2], Some(1080));
        assert_eq!(outcome, socks::Handshake::Refused);
        assert_eq!(fake.output, [5, 0xff]);
        // A request cut short.
        let (outcome, _) = shake(vec![5, 1, 0, 5, 1, 0, 3, 9, b'l'], Some(1080));
        assert_eq!(outcome, socks::Handshake::Refused);
    }

    #[test]
    fn socks_probes_are_told_apart() {
        let (outcome, fake) = shake(request(1, &name("localhost"), 1080), Some(1080));
        assert_eq!(
            outcome,
            socks::Handshake::Probe(Probe::Proxied("localhost".into()))
        );
        assert_eq!(fake.output[2..], socks::reply(socks::NOT_ALLOWED));
        let (outcome, _) = shake(request(1, &v4([127, 0, 0, 1]), 1080), Some(1080));
        assert_eq!(
            outcome,
            socks::Handshake::Probe(Probe::Proxied("127.0.0.1".into()))
        );
        // A page that loaded the listener itself.
        let (outcome, fake) = shake(b"GET / HTTP/1.1\r\n\r\n".to_vec(), Some(1080));
        assert_eq!(outcome, socks::Handshake::Probe(Probe::Direct));
        assert!(fake.output.is_empty());
    }

    #[test]
    fn the_listener_s_own_port_is_routed_when_no_probe_runs() {
        // A listed server on the thread's computer may use the same number.
        let (outcome, fake) = shake(request(1, &name("localhost"), 1080), None);
        assert_eq!(outcome, socks::Handshake::Connect(1080));
        assert_eq!(fake.output, [5, 0]);
        // A connection that does not speak SOCKS is just refused.
        let (outcome, fake) = shake(b"GET / HTTP/1.1\r\n\r\n".to_vec(), None);
        assert_eq!(outcome, socks::Handshake::Refused);
        assert!(fake.output.is_empty());
        // Port 0 stays refused.
        let (outcome, _) = shake(request(1, &name("localhost"), 0), None);
        assert_eq!(outcome, socks::Handshake::Refused);
    }

    #[test]
    fn bytes_sent_right_after_a_request_stay_for_the_reader() {
        let input = [request(1, &name("localhost"), 5173), b"GET".to_vec()].concat();
        let (outcome, mut fake) = shake(input, Some(1080));
        assert_eq!(outcome, socks::Handshake::Connect(5173));
        let mut rest = Vec::new();
        fake.input.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"GET");
    }

    #[test]
    fn connect_events_encode_their_port() {
        assert_eq!(
            encode_events(&[Event::Connect(3, 5173)]),
            [6, 3, 0, 0, 0, 2, 0, 0, 0, 0x35, 0x14]
        );
    }

    /// Greets a SOCKS listener and asks for `destination:port`; the reply code.
    fn socks_connect(listener: u16, destination: &[u8], port: u16) -> (TcpStream, u8) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, listener)).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.write_all(&request(1, destination, port)).unwrap();
        let mut chosen = [0u8; 2];
        stream.read_exact(&mut chosen).unwrap();
        assert_eq!(chosen, [5, 0]);
        let mut reply = [0u8; 10];
        stream.read_exact(&mut reply).unwrap();
        (stream, reply[1])
    }

    /// A dev server that answers each request with `body` and closes.
    fn server(body: &'static [u8]) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut seen = Vec::new();
                let mut byte = [0u8; 1];
                while !seen.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    seen.push(byte[0]);
                }
                let _ = stream.write_all(body);
            }
        });
        port
    }

    /// Stands in for the app and the daemon: a request for a listed port is
    /// carried to it (the tunnel), anything else is refused. Returns the
    /// ports it was asked for, once `stop` is set.
    fn carry(
        forward: Arc<Forward>,
        listed: Vec<u16>,
        stop: Arc<AtomicBool>,
    ) -> thread::JoinHandle<Vec<u16>> {
        thread::spawn(move || {
            let mut asked = Vec::new();
            let mut upstream: HashMap<u32, (TcpStream, u64)> = HashMap::new();
            while !stop.load(Ordering::SeqCst) {
                for event in forward.next_events(Duration::from_millis(50)) {
                    match event {
                        Event::Connect(id, port) => {
                            asked.push(port);
                            if !listed.contains(&port) {
                                forward.answer(id, false).unwrap();
                                continue;
                            }
                            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
                            let mut reading = stream.try_clone().unwrap();
                            forward.answer(id, true).unwrap();
                            let back = Arc::clone(&forward);
                            thread::spawn(move || {
                                let mut buffer = [0u8; 4096];
                                while let Ok(read) = reading.read(&mut buffer) {
                                    if read == 0 || back.write(id, &buffer[..read]).is_err() {
                                        break;
                                    }
                                }
                                back.eof(id);
                            });
                            upstream.insert(id, (stream, 0));
                        }
                        Event::Data(id, bytes) => {
                            if let Some((stream, total)) = upstream.get_mut(&id) {
                                stream.write_all(&bytes).unwrap();
                                *total += bytes.len() as u64;
                                forward.credit(id, *total);
                            }
                        }
                        Event::Eof(id) => {
                            if let Some((stream, _)) = upstream.get(&id) {
                                let _ = stream.shutdown(Shutdown::Write);
                            }
                        }
                        _ => {}
                    }
                }
            }
            asked
        })
    }

    /// The two-port fixture: a page on one port fetching an API on another,
    /// both on the thread's computer, each by the name the page uses.
    #[test]
    fn a_page_on_one_port_reaches_another_through_socks() {
        let page = server(b"HTTP/1.0 200 OK\r\n\r\npage");
        let api = server(b"HTTP/1.0 200 OK\r\n\r\napi");
        let unlisted = server(b"HTTP/1.0 200 OK\r\n\r\nsecret");
        let forward = Arc::new(Forward::socks().unwrap());
        assert!(forward.is_socks());
        let stop = Arc::new(AtomicBool::new(false));
        let app = carry(Arc::clone(&forward), vec![page, api], Arc::clone(&stop));

        let fetch = |destination: Vec<u8>, port: u16| {
            let (mut stream, code) = socks_connect(forward.port(), &destination, port);
            assert_eq!(code, socks::SUCCEEDED, "{destination:?}:{port}");
            stream.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            String::from_utf8(answer).unwrap()
        };
        assert!(fetch(name("localhost"), page).ends_with("page"));
        assert!(fetch(name("localhost"), api).ends_with("api"));
        assert!(fetch(v4([127, 0, 0, 1]), api).ends_with("api"));
        assert!(fetch(name("0.0.0.0"), page).ends_with("page"));

        // A port the thread does not list is refused by the app.
        let (_, code) = socks_connect(forward.port(), &name("localhost"), unlisted);
        assert_eq!(code, socks::NOT_ALLOWED);
        // Another host never reaches the app at all.
        let (_, code) = socks_connect(forward.port(), &name("example.com"), page);
        assert_eq!(code, socks::NOT_ALLOWED);
        let (_, code) = socks_connect(forward.port(), &v4([192, 168, 1, 1]), page);
        assert_eq!(code, socks::NOT_ALLOWED);

        stop.store(true, Ordering::SeqCst);
        let asked = app.join().unwrap();
        assert_eq!(asked, [page, api, api, page, unlisted]);
    }

    #[test]
    fn a_socks_listener_notes_its_probes() {
        let forward = Forward::socks().unwrap();
        forward.probing(true);
        let (_, code) = socks_connect(forward.port(), &name("localhost"), forward.port());
        assert_eq!(code, socks::NOT_ALLOWED);
        assert_eq!(
            forward.wait_probe(WAIT),
            Some(Probe::Proxied("localhost".into()))
        );
        let mut direct = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port())).unwrap();
        direct.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(forward.wait_probe(WAIT), Some(Probe::Direct));
        assert_eq!(forward.wait_probe(Duration::from_millis(50)), None);
        // Neither reached the app.
        assert!(forward.next_events(Duration::from_millis(100)).is_empty());
        forward.clear_probes();

        // Once the probe is over, the same port is an ordinary request.
        forward.probing(false);
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port())).unwrap();
        client
            .write_all(&request(1, &name("localhost"), forward.port()))
            .unwrap();
        let events = events_until(&forward, |events| !events.is_empty());
        assert!(
            matches!(events[..], [Event::Connect(_, port)] if port == forward.port()),
            "{events:?}"
        );
        assert_eq!(forward.wait_probe(Duration::from_millis(50)), None);
    }

    #[test]
    fn a_lost_or_stopped_listener_is_not_listening() {
        let (shared, _events) = shared();
        assert!(!shared.lost.load(Ordering::SeqCst));
        accept_with(
            || {
                Err(io::Error::from_raw_os_error(if cfg!(windows) {
                    10038
                } else {
                    9
                }))
            },
            &shared,
            |_| panic!("a lost listener is not waited on"),
        );
        assert!(shared.lost.load(Ordering::SeqCst));
        let forward = Forward::socks().unwrap();
        assert!(forward.is_listening());
        forward.stop();
        assert!(!forward.is_listening());
    }

    #[test]
    fn a_socks_listener_can_be_made_again_on_its_port() {
        // A port nothing holds any more, as a lost listener's is.
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let again = Forward::socks_on(port).unwrap();
        assert_eq!(again.port(), port);
        assert!(again.is_socks());
        // Taken while it listens.
        assert!(Forward::socks_on(port).is_err());
    }

    #[test]
    fn a_request_is_answered_once_and_before_any_bytes() {
        let forward = Forward::socks().unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port())).unwrap();
        client.set_read_timeout(Some(WAIT)).unwrap();
        client
            .write_all(&request(1, &name("localhost"), 5173))
            .unwrap();
        let events = events_until(&forward, |events| !events.is_empty());
        assert_eq!(events, [Event::Connect(1, 5173)]);
        assert!(forward.write(1, b"too early").is_err());
        forward.answer(1, true).unwrap();
        assert!(forward.answer(1, true).is_err());
        forward.write(1, b"hello").unwrap();
        let mut seen = [0u8; 2 + 10 + 5];
        client.read_exact(&mut seen).unwrap();
        assert_eq!(&seen[..2], [5, 0]);
        assert_eq!(seen[2..12], socks::reply(socks::SUCCEEDED));
        assert_eq!(&seen[12..], b"hello");
        // A plain forward's connection has no request to answer.
        let plain = Forward::listen().unwrap();
        let _browser = connect(&plain);
        events_until(&plain, |events| events.contains(&Event::Opened(1)));
        assert!(plain.answer(1, true).is_err());
        assert!(!plain.is_socks());
    }

    #[test]
    fn a_refused_request_ends_its_connection() {
        let forward = Forward::socks().unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port())).unwrap();
        client.set_read_timeout(Some(WAIT)).unwrap();
        client
            .write_all(&request(1, &name("localhost"), 5173))
            .unwrap();
        events_until(&forward, |events| !events.is_empty());
        forward.answer(1, false).unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).unwrap();
        assert_eq!(
            answer,
            [vec![5, 0], socks::reply(socks::NOT_ALLOWED).to_vec()].concat()
        );
        assert_eq!(forward.connection_count(), 0);
    }

    #[test]
    fn a_reset_ends_a_waiting_poll_and_keeps_the_listener() {
        let forward = Arc::new(Forward::socks().unwrap());
        let port = forward.port();
        let mut before = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        before.set_read_timeout(Some(WAIT)).unwrap();
        before
            .write_all(&request(1, &name("localhost"), 5173))
            .unwrap();
        events_until(&forward, |events| !events.is_empty());
        // A page's long poll that outlived the page.
        let waiting = Arc::clone(&forward);
        let stale = thread::spawn(move || {
            let started = std::time::Instant::now();
            let events = waiting.next_events(Duration::from_secs(20));
            (events, started.elapsed())
        });
        thread::sleep(Duration::from_millis(100));
        forward.reset();
        let (events, waited) = stale.join().unwrap();
        assert!(events.is_empty(), "{events:?}");
        assert!(waited < Duration::from_secs(5), "{waited:?}");
        // Its connections ended; the listener and its port stay.
        let mut rest = Vec::new();
        let _ = before.read_to_end(&mut rest);
        assert_eq!(forward.connection_count(), 0);
        assert_eq!(forward.port(), port);
        let mut after = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        after
            .write_all(&request(1, &name("localhost"), 8000))
            .unwrap();
        let events = events_until(&forward, |events| !events.is_empty());
        assert!(
            matches!(events[..], [Event::Connect(_, 8000)]),
            "{events:?}"
        );
    }

    #[test]
    fn lsof_rows_name_the_peer_s_user() {
        let peer = SocketAddr::from(([127, 0, 0, 1], 54321));
        let ours = SocketAddr::from(([127, 0, 0, 1], 8080));
        // Our own process holds the other end of the same connection.
        let output = "p100\nu501\nf5\nn127.0.0.1:8080->127.0.0.1:54321\np200\nu502\nf7\nn127.0.0.1:54321->127.0.0.1:8080\n";
        assert_eq!(owner::lsof_owner(output, peer, ours), Some(502));
        // Another user's client has no row (lsof cannot see it).
        let output = "p100\nu501\nf5\nn127.0.0.1:8080->127.0.0.1:54321\n";
        assert_eq!(owner::lsof_owner(output, peer, ours), None);
        assert_eq!(owner::lsof_owner("", peer, ours), None);
        // A dual-stack client's socket is an IPv6 one, spelled v4-mapped.
        let output = "p100\nu501\nf5\nn127.0.0.1:8080->127.0.0.1:54321\np300\nu503\nf9\nn[::ffff:127.0.0.1]:54321->[::ffff:127.0.0.1]:8080\n";
        assert_eq!(owner::lsof_owner(output, peer, ours), Some(503));
        // A listening socket or garbage is no match.
        let output = "p100\nu501\nf5\nn*:54321\nf6\nnnonsense\n";
        assert_eq!(owner::lsof_owner(output, peer, ours), None);
    }

    #[test]
    fn tcp_table_rows_name_the_peer_s_process() {
        let peer = SocketAddr::from(([127, 0, 0, 1], 54321));
        let ours = SocketAddr::from(([127, 0, 0, 1], 8080));
        let rows = [
            (ours, peer, 10),
            (peer, ours, 20),
            (peer, SocketAddr::from(([127, 0, 0, 1], 9090)), 30),
        ];
        assert_eq!(owner::row_owner(rows, peer, ours), Some(20));
        assert_eq!(owner::row_owner(rows[..1].to_vec(), peer, ours), None);
        // A dual-stack client's row is in the IPv6 table, v4-mapped.
        let mapped = |address: SocketAddr| match address {
            SocketAddr::V4(v4) => SocketAddr::from((v4.ip().to_ipv6_mapped(), v4.port())),
            other => other,
        };
        let v6_rows = [
            (mapped(ours), mapped(peer), 10),
            (mapped(peer), mapped(ours), 40),
        ];
        assert_eq!(owner::row_owner(v6_rows, peer, ours), Some(40));
        assert_eq!(owner::canonical(mapped(peer)), peer);
        let v6_peer = SocketAddr::from((Ipv6Addr::LOCALHOST, 54321));
        assert_eq!(owner::canonical(v6_peer), v6_peer);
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
