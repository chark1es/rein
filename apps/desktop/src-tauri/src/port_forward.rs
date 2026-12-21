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
//!
//! The desktop's browser tabs also use SOCKS listeners made here
//! (`browser_socks.rs`, ADR-216). They share these commands. A computer's
//! listener (`computer:<key>`) outlives a page load on its port, since a
//! webview's proxy is fixed when it is made: `forward_stop_all` only ends
//! its connections. An agent's tab's (`agent:<tab>`) belongs to the page,
//! whose tabs close with it, so `forward_stop_all` stops it like a forward.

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
    /// SOCKS listeners by the view's key (ADR-216). Never locked while
    /// `open` is held.
    kept: Mutex<HashMap<String, u32>>,
    /// The port each listener last had, so one whose listener was lost is
    /// made again on it: a webview's proxy is fixed when it is made. A
    /// computer's is kept for the app's life; an agent's tab's until it is
    /// stopped on purpose or the page loads again. Never locked while `open`
    /// is held.
    ports: Mutex<HashMap<String, u16>>,
}

/// The key prefix of a SOCKS listener kept for the app's life: a computer's,
/// shared by the person's tabs of it. Any other key is an agent's tab's.
const APP_LIFE: &str = "computer:";

impl Forwards {
    pub(crate) fn get(&self, forward: u32) -> Result<Arc<Forward>, String> {
        self.open
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&forward)
            .cloned()
            .ok_or_else(|| "that forward is stopped".to_owned())
    }

    /// Registers a new forward; its id.
    fn add(&self, forward: Forward) -> Result<u32, String> {
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        if open.len() >= MAX_FORWARDS {
            return Err("too many forwards are open".into());
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        open.insert(id, Arc::new(forward));
        Ok(id)
    }

    /// The listener kept under `key`, made by `make` the first time, or
    /// again once its listener is gone: its id and the listener. `make`
    /// hears the port the listener had before, if any.
    #[allow(dead_code)] // The desktop's browser tabs only; the phone includes this file too.
    pub(crate) fn kept_or(
        &self,
        key: &str,
        make: impl FnOnce(Option<u16>) -> std::io::Result<Forward>,
    ) -> Result<(u32, Arc<Forward>), String> {
        let mut kept = self.kept.lock().unwrap_or_else(|p| p.into_inner());
        let mut stale = None;
        if let Some(&id) = kept.get(key) {
            match self.get(id) {
                Ok(forward) if forward.is_listening() => return Ok((id, forward)),
                // Its listener was lost, and the view has not stopped it yet.
                Ok(_) => {
                    stale = self
                        .open
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                }
                Err(_) => {}
            }
            kept.remove(key);
        }
        if let Some(stale) = stale {
            stale.stop();
        }
        let last = self
            .ports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .copied();
        let forward = make(last).map_err(|error| error.to_string())?;
        let port = forward.port();
        let id = self.add(forward)?;
        kept.insert(key.to_owned(), id);
        self.ports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_owned(), port);
        Ok((id, self.get(id)?))
    }

    /// Takes what a page load ends: every forward and agent's tab's
    /// listener, to stop, and keeps each computer's listener, to reset.
    /// Returns `(reset, stopped)`.
    fn take_page_listeners(&self) -> (Vec<Arc<Forward>>, Vec<Arc<Forward>>) {
        let keep: Vec<u32> = {
            let mut kept = self.kept.lock().unwrap_or_else(|p| p.into_inner());
            kept.retain(|key, _| key.starts_with(APP_LIFE));
            kept.values().copied().collect()
        };
        // The new page's agent tabs are new: no port of an old one is kept.
        self.ports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|key, _| key.starts_with(APP_LIFE));
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        let (reset, stopped): (Vec<_>, Vec<_>) =
            open.drain().partition(|(id, _)| keep.contains(id));
        open.extend(reset.iter().map(|(id, forward)| (*id, Arc::clone(forward))));
        (
            reset.into_iter().map(|(_, forward)| forward).collect(),
            stopped.into_iter().map(|(_, forward)| forward).collect(),
        )
    }

    /// Takes forward `id` out, to stop. An agent's tab's listener stopped
    /// while it still listens (its tab closed) forgets its port too; one the
    /// OS took away keeps it, so it is made again on the port its tab's
    /// webview was made with.
    fn take(&self, id: u32) -> Option<Arc<Forward>> {
        let removed = self
            .open
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
        let mut gone = Vec::new();
        self.kept
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|key, kept| {
                let ours = *kept == id;
                if ours {
                    gone.push(key.clone());
                }
                !ours
            });
        if removed
            .as_ref()
            .is_some_and(|forward| forward.is_listening())
        {
            let mut ports = self.ports.lock().unwrap_or_else(|p| p.into_inner());
            for key in gone.iter().filter(|key| !key.starts_with(APP_LIFE)) {
                ports.remove(key);
            }
        }
        removed
    }

    /// The listener kept under `key`, if there is one.
    #[allow(dead_code)] // As above.
    pub(crate) fn kept(&self, key: &str) -> Option<Arc<Forward>> {
        let id = *self
            .kept
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)?;
        self.get(id).ok()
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

impl Listening {
    pub(crate) fn new(forward: u32, port: u16) -> Self {
        Self {
            forward,
            port,
            localhost: true,
            text: TEXT_IPC,
        }
    }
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
    let id = state.add(forward)?;
    Ok(Listening::new(id, port))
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

/// Stops a forward and ends its connections (a kept SOCKS listener too:
/// an agent's tab closed).
#[tauri::command]
pub async fn forward_stop(forward: u32, state: tauri::State<'_, Forwards>) -> Result<(), String> {
    if let Some(forward) = state.take(forward) {
        blocking(move || forward.stop()).await?;
    }
    Ok(())
}

/// Stops every forward. The app calls it once when its page loads: forwards
/// a page started belong to that page, and a reload or an interface update
/// leaves the old ones with nothing to serve them. So does an agent's tab's
/// SOCKS listener: the new page's tabs are new. A computer's SOCKS listener
/// only ends its connections and starts a new event channel: the next page
/// finds it on the same port.
#[tauri::command]
pub async fn forward_stop_all(state: tauri::State<'_, Forwards>) -> Result<(), String> {
    let (reset, stopped) = state.take_page_listeners();
    if reset.is_empty() && stopped.is_empty() {
        return Ok(());
    }
    blocking(move || {
        for forward in reset {
            forward.reset();
        }
        for forward in stopped {
            forward.stop();
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_load_keeps_only_each_computer_s_socks_listener() {
        let forwards = Forwards::default();
        let (person, _) = forwards
            .kept_or("computer:a", |_| Forward::socks())
            .unwrap();
        let (agent, _) = forwards.kept_or("agent:t1", |_| Forward::socks()).unwrap();
        let plain = forwards.add(Forward::listen().unwrap()).unwrap();

        let (reset, stopped) = forwards.take_page_listeners();
        assert_eq!(reset.len(), 1);
        assert_eq!(stopped.len(), 2);
        // The agent's listener is gone from both maps, its slot free.
        assert!(forwards.get(person).is_ok());
        assert!(forwards.get(agent).is_err());
        assert!(forwards.get(plain).is_err());
        assert!(forwards.kept("computer:a").is_some());
        assert!(forwards.kept("agent:t1").is_none());
        assert_eq!(forwards.open.lock().unwrap().len(), 1);
        for forward in stopped {
            forward.stop();
        }
        // The next page finds the computer's listener as it was.
        let (again, _) = forwards
            .kept_or("computer:a", |_| panic!("kept, not made again"))
            .unwrap();
        assert_eq!(again, person);
    }

    #[test]
    fn a_lost_socks_listener_is_made_again_on_its_port() {
        let forwards = Forwards::default();
        let (first, forward) = forwards
            .kept_or("computer:a", |_| Forward::socks())
            .unwrap();
        let port = forward.port();
        // Its listener is gone (as a lost one is) before the view stopped it.
        forward.stop();
        let (second, _) = forwards
            .kept_or("computer:a", |last| {
                assert_eq!(last, Some(port));
                Forward::socks()
            })
            .unwrap();
        assert_ne!(second, first);
        assert!(forwards.get(first).is_err());
        assert_eq!(forwards.open.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_lost_agent_listener_is_made_again_on_its_port_until_its_tab_closes() {
        let forwards = Forwards::default();
        let (first, agent) = forwards.kept_or("agent:t1", |_| Forward::socks()).unwrap();
        let port = agent.port();
        // Lost, then stopped by the view (as it stops a lost listener): its
        // tab's webview still has the port, so the port is kept.
        agent.stop();
        assert!(forwards.take(first).is_some());
        let (second, again) = forwards
            .kept_or("agent:t1", |last| {
                assert_eq!(last, Some(port));
                Forward::socks()
            })
            .unwrap();
        // The tab closed: its listener, still listening, is stopped on purpose.
        assert!(again.is_listening());
        assert!(forwards.take(second).is_some());
        again.stop();
        forwards
            .kept_or("agent:t1", |last| {
                assert_eq!(last, None);
                Forward::socks()
            })
            .unwrap();
        // A page load forgets every agent's port, and keeps each computer's.
        forwards
            .kept_or("computer:a", |_| Forward::socks())
            .unwrap();
        let (reset, stopped) = forwards.take_page_listeners();
        for forward in reset.into_iter().chain(stopped) {
            forward.stop();
        }
        let ports = forwards.ports.lock().unwrap();
        assert!(ports.contains_key("computer:a"));
        assert!(!ports.contains_key("agent:t1"));
    }
}
