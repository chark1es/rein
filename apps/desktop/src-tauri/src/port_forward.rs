//! Local forwards for preview tunnels (ADR-158), shared by the desktop and
//! phone shells (the phone includes this file by path).
//!
//! The app opens a dev server that runs on another computer by asking for a
//! forward: the shell listens on `127.0.0.1:<free port>` and the app carries
//! each connection through a preview tunnel. The listener and its flow
//! control live in `rein-port-forward`; this module is the IPC around it.
//!
//! Events reach the app through `forward_next`, a long poll answered with raw
//! bytes (`rein_port_forward::encode_events`). Bytes from the server arrive
//! with `forward_write`, naming the forward and connection in headers. The
//! body is raw bytes on the desktop and iOS; Android's IPC always carries
//! JSON, so there the same bytes arrive as an array of numbers (base64 text
//! is accepted too). A view that heard `text` from `forward_listen` sends
//! base64 and asks `forward_next` for base64 (ADR-205): a third of the bytes
//! and one string to parse on the phone's UI thread. Every command runs off
//! the main thread: a socket write can block.
//!
//! A forward takes the dev server's own port when nothing here serves it on
//! any loopback name, so `localhost:<port>` is the same page on both
//! machines (`localhost` in the answer says the view may load it so).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_port_forward::{
    Forward, MAX_WRITE, bytes_from_base64, bytes_from_json_array, encode_base64, encode_events,
};
use serde::Serialize;

/// Forwards one app may hold; each is one dev server.
const MAX_FORWARDS: usize = 32;

/// How long one `forward_next` waits before answering with nothing.
const POLL_WAIT: Duration = Duration::from_secs(20);

/// The shell's open forwards, by id.
#[derive(Default)]
pub struct Forwards {
    open: Mutex<HashMap<u32, Arc<Forward>>>,
    next: AtomicU32,
}

impl Forwards {
    fn get(&self, forward: u32) -> Result<Arc<Forward>, String> {
        self.open
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&forward)
            .cloned()
            .ok_or_else(|| "that forward is stopped".to_owned())
    }
}

/// A new forward's id and loopback port.
#[derive(Debug, Serialize)]
pub struct Listening {
    forward: u32,
    port: u16,
    /// Nothing here serves `port` on IPv6 either, so `localhost` reaches only
    /// this forward on it.
    localhost: bool,
    /// This shell's IPC carries only JSON: bodies go as base64 text.
    text: bool,
}

/// Whether this platform's IPC carries only JSON.
const TEXT_IPC: bool = cfg!(target_os = "android");

fn header_u32(request: &tauri::ipc::Request<'_>, name: &str) -> Result<u32, String> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("the {name} header is missing"))
}

/// A `forward_write` body's bytes, in whichever form the platform's IPC
/// delivered them (see the module docs).
fn body_bytes(body: &tauri::ipc::InvokeBody) -> Result<Vec<u8>, String> {
    match body {
        tauri::ipc::InvokeBody::Raw(data) if data.len() <= MAX_WRITE => Ok(data.clone()),
        tauri::ipc::InvokeBody::Raw(_) => {
            Err(format!("a write may carry at most {MAX_WRITE} bytes"))
        }
        tauri::ipc::InvokeBody::Json(serde_json::Value::Array(items)) => {
            bytes_from_json_array(items.iter().map(serde_json::Value::as_u64))
        }
        tauri::ipc::InvokeBody::Json(serde_json::Value::String(text)) => bytes_from_base64(text),
        tauri::ipc::InvokeBody::Json(_) => Err("the body must be bytes".into()),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

/// Starts a forward, on `prefer` (the dev server's port, or the one this
/// forward had before) when nothing here serves it.
#[tauri::command]
pub async fn forward_listen(
    prefer: Option<u16>,
    state: tauri::State<'_, Forwards>,
) -> Result<Listening, String> {
    if state.open.lock().unwrap_or_else(|p| p.into_inner()).len() >= MAX_FORWARDS {
        return Err("too many forwards are open".into());
    }
    let forward = blocking(move || Forward::listen_on(prefer))
        .await?
        .map_err(|error| error.to_string())?;
    let port = forward.port();
    let id = state.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    state
        .open
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(id, Arc::new(forward));
    Ok(Listening {
        forward: id,
        port,
        localhost: true,
        text: TEXT_IPC,
    })
}

/// The forward's next events, as raw bytes, or as base64 text when the view
/// asks for `text`; empty after a quiet wait.
#[tauri::command]
pub async fn forward_next(
    forward: u32,
    text: Option<bool>,
    state: tauri::State<'_, Forwards>,
) -> Result<tauri::ipc::Response, String> {
    let forward = state.get(forward)?;
    let events = blocking(move || forward.next_events(POLL_WAIT)).await?;
    let encoded = encode_events(&events);
    if text.unwrap_or(false) {
        let json = serde_json::to_string(&encode_base64(&encoded)).map_err(|e| e.to_string())?;
        return Ok(tauri::ipc::Response::new(
            tauri::ipc::InvokeResponseBody::Json(json),
        ));
    }
    Ok(tauri::ipc::Response::new(encoded))
}

/// Writes the server's bytes to one connection. The body is the bytes (raw,
/// or JSON on Android); `x-forward` and `x-conn` name the connection.
#[tauri::command]
pub async fn forward_write(
    request: tauri::ipc::Request<'_>,
    state: tauri::State<'_, Forwards>,
) -> Result<(), String> {
    let data = body_bytes(request.body())?;
    let forward = state.get(header_u32(&request, "x-forward")?)?;
    let connection = header_u32(&request, "x-conn")?;
    blocking(move || forward.write(connection, &data))
        .await?
        .map_err(|error| error.to_string())
}

/// The app took `total` bytes from a connection so far.
#[tauri::command]
pub async fn forward_credit(
    forward: u32,
    conn: u32,
    total: u64,
    state: tauri::State<'_, Forwards>,
) -> Result<(), String> {
    state.get(forward)?.credit(conn, total);
    Ok(())
}

/// The server sent everything; the browser reads its end.
#[tauri::command]
pub async fn forward_eof(
    forward: u32,
    conn: u32,
    state: tauri::State<'_, Forwards>,
) -> Result<(), String> {
    let forward = state.get(forward)?;
    blocking(move || forward.eof(conn)).await
}

/// Ends one connection.
#[tauri::command]
pub async fn forward_close(
    forward: u32,
    conn: u32,
    state: tauri::State<'_, Forwards>,
) -> Result<(), String> {
    let forward = state.get(forward)?;
    blocking(move || forward.close(conn)).await
}

/// Stops a forward and ends its connections.
#[tauri::command]
pub async fn forward_stop(forward: u32, state: tauri::State<'_, Forwards>) -> Result<(), String> {
    let removed = state
        .open
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&forward);
    if let Some(forward) = removed {
        blocking(move || forward.stop()).await?;
    }
    Ok(())
}

/// Stops every forward. The app calls it once when its page loads: forwards
/// a page started belong to that page, and a reload or an interface update
/// leaves the old ones with nothing to serve them.
#[tauri::command]
pub async fn forward_stop_all(state: tauri::State<'_, Forwards>) -> Result<(), String> {
    let stopped: Vec<Arc<Forward>> = state
        .open
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, forward)| forward)
        .collect();
    if stopped.is_empty() {
        return Ok(());
    }
    blocking(move || {
        for forward in stopped {
            forward.stop();
        }
    })
    .await
}
