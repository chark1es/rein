//! A loopback listener that hands each connection to the app (ADR-158).
//!
//! The desktop and phone shells forward a dev server on another computer to
//! this device: the shell listens on `127.0.0.1:<free port>`, and the app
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

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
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
}

impl Event {
    fn tag(&self) -> u8 {
        match self {
            Self::Opened(_) => 1,
            Self::Data(..) => 2,
            Self::Eof(_) => 3,
            Self::Closed(..) => 4,
        }
    }

    fn connection(&self) -> u32 {
        match self {
            Self::Opened(id) | Self::Data(id, _) | Self::Eof(id) | Self::Closed(id, _) => *id,
        }
    }

    fn payload(&self) -> &[u8] {
        match self {
            Self::Data(_, bytes) => bytes,
            Self::Closed(_, Some(message)) => message.as_bytes(),
            Self::Opened(_) | Self::Eof(_) | Self::Closed(_, None) => &[],
        }
    }
}

/// Encodes events for the app: per event a kind byte (1 opened, 2 data,
/// 3 eof, 4 closed), the connection id and the payload length as
/// little-endian `u32`s, then the payload (data, or a closed message).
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

struct Credit {
    /// Bytes the app has credited.
    total: Mutex<u64>,
    changed: Condvar,
}

struct Connection {
    stream: TcpStream,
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

impl Forward {
    /// Listens on a free loopback port.
    pub fn listen() -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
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
        let mut stream = self.stream(connection)?;
        stream.write_all(data)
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

    fn stream(&self, connection: u32) -> io::Result<TcpStream> {
        self.shared
            .lock()
            .get(&connection)
            .map(|entry| entry.stream.try_clone())
            .unwrap_or_else(|| {
                Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "that connection is closed",
                ))
            })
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

fn accept(listener: TcpListener, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stopped.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        if shared.lock().len() >= MAX_CONNECTIONS {
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let _ = stream.set_nodelay(true);
        let Ok(reader) = stream.try_clone() else {
            continue;
        };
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
        let reading = Arc::clone(&shared);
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
    mut stream: TcpStream,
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
        match stream.read(&mut buffer[..want]) {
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
}
