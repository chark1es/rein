//! SOCKS listeners for the browser's tabs of a thread on another computer
//! (ADR-216).
//!
//! A browser tab of a thread on another computer sends its loopback names
//! (`localhost`, `*.localhost`, 127/8, `::1`) to one of these listeners
//! (WebView2's `--proxy-server`, or the data store's proxy on macOS 14+).
//! The listener hears which port a connection asks for, and the view carries
//! it through a preview tunnel to the thread's computer when the thread
//! lists that port, or refuses it. The page keeps its own address, so
//! `localhost:5173` fetching `localhost:8000`, an OAuth callback and a CORS
//! allowlist all mean the thread's computer.
//!
//! The listener is `rein_port_forward::Forward::socks`, so the forward
//! commands (`forward_next`, `forward_write`, …) serve it too; these two add
//! making one and answering its requests. What keeps it a local proxy only:
//!
//! - it listens on `127.0.0.1` only;
//! - a connection from another OS user's process is refused (the owner
//!   check in `rein-port-forward`): no SOCKS client of a webview can
//!   authenticate, so this check stands in for it;
//! - only CONNECT to a loopback name or address is heard: another name is
//!   refused without a lookup, so a DNS name that resolves to loopback is
//!   refused too;
//! - the view opens a tunnel only for a port the thread's server list names,
//!   and the computer checks that list again before it dials.
//!
//! Not for the Preview tab's frame or the phone: the Preview frame lives in
//! the app's own webview, whose traffic must keep reaching rein's own
//! services and cannot be proxied per page, so it keeps the plain forward
//! (ADR-158); and an iPhone's WebKit never sends loopback hosts to a proxy at
//! all (t3code #38045), so the phone keeps its forward too.
//!
//! Person tabs share one listener per computer (`computer:<key>`), kept for
//! the app's life with its port, because a webview's proxy is fixed when it
//! is made and WebView2 starts one browser per data folder with one set of
//! arguments. An agent's tab gets one of its own (`agent:<tab>`), so its
//! pages reach only its own thread's servers; it stops when the tab closes.

use rein_port_forward::Forward;

use crate::port_forward::{Forwards, Listening};

/// The longest key the view may name a listener by.
const MAX_KEY: usize = 160;

/// Whether `key` is a listener key: printable ASCII, not too long.
fn valid_key(key: &str) -> bool {
    (1..=MAX_KEY).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The SOCKS listener named `key`, made the first time it is asked for: the
/// same id and port on every later call, across page loads.
#[tauri::command]
pub async fn forward_socks(
    key: String,
    state: tauri::State<'_, Forwards>,
) -> Result<Listening, String> {
    if !valid_key(&key) {
        return Err("that is not a listener key".into());
    }
    let (id, forward) = state.kept_or(&key, Forward::socks)?;
    Ok(Listening::new(id, forward.port()))
}

/// Answers a SOCKS request: `granted` once its tunnel is open.
#[tauri::command]
pub async fn forward_answer(
    forward: u32,
    conn: u32,
    granted: bool,
    state: tauri::State<'_, Forwards>,
) -> Result<(), String> {
    let forward = state.get(forward)?;
    tauri::async_runtime::spawn_blocking(move || forward.answer(conn, granted))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_keys_are_short_printable_ascii() {
        assert!(valid_key("computer:machine:abc"));
        assert!(valid_key("agent:t1"));
        for bad in ["", "a b", "caf\u{e9}", "a\nb", &"k".repeat(MAX_KEY + 1)] {
            assert!(!valid_key(bad), "{bad:?}");
        }
    }
}
