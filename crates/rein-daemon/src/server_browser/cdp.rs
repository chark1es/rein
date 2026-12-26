//! The Chrome DevTools Protocol over a private pipe (ADR-280).
//!
//! The daemon talks to its browser over one socket pair both ends of which it
//! made. There is no debugging port: nothing else on the computer, and no
//! page, can reach the browser's controls. Messages are JSON, each ended by a
//! NUL byte.
//!
//! Nothing here logs a message: one can hold what a person types or what a
//! page shows.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{mpsc, oneshot};

/// How long a command waits for its answer.
const ANSWER_WAIT: Duration = Duration::from_secs(20);

/// Largest message read. A still or a screenshot is a few MiB at most.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Why a command failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdpError {
    /// The browser is gone.
    Closed,
    /// It did not answer in time.
    TimedOut,
    /// It refused, in its own words.
    Refused(String),
}

impl std::fmt::Display for CdpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("the browser stopped"),
            Self::TimedOut => f.write_str("the browser did not answer in time"),
            Self::Refused(words) => f.write_str(words),
        }
    }
}

/// Something the browser said on its own.
pub struct Event {
    /// The session it is about; none for the browser itself.
    pub session: Option<String>,
    /// Its name, like `Page.frameNavigated`.
    pub method: String,
    /// What it says.
    pub params: Value,
}

type Answer = oneshot::Sender<Result<Value, CdpError>>;

/// Calls waiting for an answer; `None` once the browser is gone.
type Waiting = Mutex<Option<HashMap<u64, Answer>>>;

/// One browser's connection.
pub struct Cdp {
    out: mpsc::UnboundedSender<Vec<u8>>,
    waiting: Arc<Waiting>,
    next: AtomicU64,
}

fn lock(waiting: &Waiting) -> MutexGuard<'_, Option<HashMap<u64, Answer>>> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cdp {
    /// Speaks to the browser on `reader` and `writer`. The events end when it
    /// goes.
    pub fn start<R, W>(reader: R, writer: W) -> (Arc<Self>, mpsc::UnboundedReceiver<Event>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, outgoing) = mpsc::unbounded_channel();
        let (events, heard) = mpsc::unbounded_channel();
        let waiting: Arc<Waiting> = Arc::new(Mutex::new(Some(HashMap::new())));
        tokio::spawn(write(writer, outgoing));
        tokio::spawn({
            let waiting = Arc::clone(&waiting);
            async move {
                read(reader, &waiting, &events).await;
                // Dropping the senders fails every call still waiting.
                lock(&waiting).take();
            }
        });
        (
            Arc::new(Self {
                out,
                waiting,
                next: AtomicU64::new(1),
            }),
            heard,
        )
    }

    /// Sends a command now, in the order of the calls to this function, and
    /// returns the wait for its answer.
    pub fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, CdpError>> + Send + use<> {
        let answer = self.send(session, method, params);
        async move {
            match tokio::time::timeout(ANSWER_WAIT, answer).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) => Err(CdpError::Closed),
                Err(_) => Err(CdpError::TimedOut),
            }
        }
    }

    /// Sends a command whose answer nobody needs.
    pub fn tell(&self, session: Option<&str>, method: &str, params: Value) {
        drop(self.send(session, method, params));
    }

    fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> oneshot::Receiver<Result<Value, CdpError>> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        // Held over the send, so commands leave in the order of their ids.
        let mut waiting = lock(&self.waiting);
        if let Some(calls) = waiting.as_mut() {
            calls.insert(id, tx);
            if self.out.send(bytes).is_err() {
                calls.remove(&id);
            }
        }
        rx
    }
}

async fn write<W>(mut writer: W, mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>)
where
    W: AsyncWrite + Unpin,
{
    while let Some(bytes) = outgoing.recv().await {
        if writer.write_all(&bytes).await.is_err() {
            return;
        }
    }
    let _ = writer.shutdown().await;
}

async fn read<R>(mut reader: R, waiting: &Waiting, events: &mpsc::UnboundedSender<Event>)
where
    R: AsyncRead + Unpin,
{
    let mut chunk = vec![0u8; 64 * 1024];
    let mut held: Vec<u8> = Vec::new();
    loop {
        let read = match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        for part in chunk[..read].split_inclusive(|byte| *byte == 0) {
            let whole = part.last() == Some(&0);
            held.extend_from_slice(if whole { &part[..part.len() - 1] } else { part });
            if held.len() > MAX_MESSAGE {
                return;
            }
            if whole {
                hear(&held, waiting, events);
                held.clear();
            }
        }
    }
}

fn hear(message: &[u8], waiting: &Waiting, events: &mpsc::UnboundedSender<Event>) {
    let Ok(Value::Object(mut message)) = serde_json::from_slice(message) else {
        return;
    };
    if let Some(id) = message.get("id").and_then(Value::as_u64) {
        let call = lock(waiting).as_mut().and_then(|calls| calls.remove(&id));
        if let Some(call) = call {
            let answer = match message.remove("error") {
                Some(error) => Err(CdpError::Refused(
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("the browser refused")
                        .chars()
                        .take(300)
                        .collect(),
                )),
                None => Ok(message.remove("result").unwrap_or(Value::Null)),
            };
            let _ = call.send(answer);
        }
        return;
    }
    let Some(Value::String(method)) = message.remove("method") else {
        return;
    };
    let session = match message.remove("sessionId") {
        Some(Value::String(session)) => Some(session),
        _ => None,
    };
    let _ = events.send(Event {
        session,
        method,
        params: message.remove("params").unwrap_or(Value::Null),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads one command as the browser would.
    async fn command(reader: &mut (impl AsyncRead + Unpin)) -> Value {
        let mut bytes = Vec::new();
        loop {
            let byte = reader.read_u8().await.unwrap();
            if byte == 0 {
                return serde_json::from_slice(&bytes).unwrap();
            }
            bytes.push(byte);
        }
    }

    #[tokio::test]
    async fn an_answer_finds_its_call_whatever_the_order_or_the_pieces() {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (reader, writer) = tokio::io::split(ours);
        let (mut heard, mut say) = tokio::io::split(theirs);
        let (cdp, mut events) = Cdp::start(reader, writer);
        let first = cdp.call(None, "Browser.getVersion", json!({}));
        let second = cdp.call(Some("s1"), "Page.enable", json!({}));
        let (one, two) = (command(&mut heard).await, command(&mut heard).await);
        assert_eq!(one["method"], "Browser.getVersion");
        assert!(one.get("sessionId").is_none());
        assert_eq!(two["sessionId"], "s1");
        let mut bytes = Vec::new();
        for message in [
            json!({"id": two["id"], "error": {"message": "no page"}}),
            json!({"method": "Page.loadEventFired", "sessionId": "s1", "params": {"n": 1}}),
            json!({"id": one["id"], "result": {"product": "Chrome"}}),
        ] {
            bytes.extend_from_slice(message.to_string().as_bytes());
            bytes.push(0);
        }
        for piece in bytes.chunks(7) {
            say.write_all(piece).await.unwrap();
        }
        assert_eq!(first.await.unwrap()["product"], "Chrome");
        assert_eq!(second.await, Err(CdpError::Refused("no page".into())));
        let event = events.recv().await.unwrap();
        assert_eq!(
            (event.session.as_deref(), event.method.as_str()),
            (Some("s1"), "Page.loadEventFired")
        );
    }

    #[tokio::test]
    async fn a_browser_that_goes_fails_its_calls_and_ends_the_events() {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (reader, writer) = tokio::io::split(ours);
        let (cdp, mut events) = Cdp::start(reader, writer);
        let waits = cdp.call(None, "Browser.getVersion", json!({}));
        drop(theirs);
        assert_eq!(waits.await, Err(CdpError::Closed));
        assert!(events.recv().await.is_none());
        assert_eq!(
            cdp.call(None, "Browser.getVersion", json!({})).await,
            Err(CdpError::Closed)
        );
    }
}
