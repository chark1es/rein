//! Agents reading and changing how a connected rein app looks.
//!
//! The theme and the sidebar's switches are saved by each app on its own
//! device, so the daemon keeps none of them: it knows which connected apps
//! answer appearance calls, sends a call to one and waits for its reply.
//!
//! - A call that names no app goes to the one the person used last.
//! - A reply counts only from the connection the call was sent to.
//! - An app that disconnects fails the calls waiting on it.
//!
//! Who may call, and what an update may hold, is decided in
//! `mcp_server::agent_tools::appearance`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_protocol::{AppAppearanceOp, AppAppearanceResult, ServerFrame};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use crate::server::Outbound;

/// How long a call waits for the app.
const CALL_WAIT: Duration = Duration::from_secs(10);

/// Most characters of a device's name an agent sees.
const MAX_NAME: usize = 80;

/// A connected app that answers appearance calls.
struct Host {
    connection: u64,
    name: String,
    platform: String,
    version: u32,
    tx: mpsc::Sender<Outbound>,
}

/// A call waiting for its reply.
struct Pending {
    connection: u64,
    reply: oneshot::Sender<AppAppearanceResult>,
}

#[derive(Default)]
struct State {
    /// The app the person used last is at the end.
    hosts: Vec<Host>,
    pending: HashMap<u64, Pending>,
}

/// A connected app, as an agent names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppRef {
    /// Names the app in a call, until it disconnects.
    pub app: String,
    /// Its device's name.
    pub name: String,
    /// `linux`, `macos`, `windows`, `android`, `ios` or `web`.
    pub platform: String,
}

/// Why a call could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// No connected app answers appearance calls.
    NoApp,
    /// The named app is not connected.
    UnknownApp,
    /// The app went away before it answered.
    AppGone,
    /// The app did not answer in time.
    TimedOut,
}

impl CallError {
    /// What the agent is told.
    pub fn words(self) -> &'static str {
        match self {
            Self::NoApp => {
                "no rein app that can do this is connected to this computer; ask the person to open rein, or to update it"
            }
            Self::UnknownApp => {
                "that app is not connected any more; appearance_read lists the ones that are"
            }
            Self::AppGone => {
                "the app disconnected before it answered; a change may still have been saved, so read it again"
            }
            Self::TimedOut => {
                "the app did not answer in time, perhaps because its device is asleep; a change may still have been saved, so read it again"
            }
        }
    }
}

/// The apps that answer appearance calls, and the calls waiting on them.
#[derive(Default)]
pub struct AppAppearanceService {
    next_call: AtomicU64,
    state: Mutex<State>,
}

fn app_id(connection: u64) -> String {
    format!("app-{connection}")
}

/// A device's own words, safe to show: one line, and not too long.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect::<String>()
        .trim()
        .to_owned()
}

impl AppAppearanceService {
    /// A service no app has offered itself to yet.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The app on `connection` answers appearance calls from now on. An
    /// `active` one becomes the app used last; any other keeps its place, or
    /// joins behind those already there, so a phone reconnecting in a pocket
    /// never takes over from the window in front of the person.
    pub fn host(
        &self,
        connection: u64,
        name: &str,
        platform: &str,
        version: u32,
        active: bool,
        tx: mpsc::Sender<Outbound>,
    ) {
        let host = Host {
            connection,
            name: plain(name),
            platform: plain(platform),
            version,
            tx,
        };
        let mut state = self.lock();
        let at = state
            .hosts
            .iter()
            .position(|host| host.connection == connection);
        if let Some(at) = at {
            state.hosts.remove(at);
        }
        let at = if active {
            state.hosts.len()
        } else {
            at.unwrap_or(0)
        };
        state.hosts.insert(at, host);
    }

    /// `connection` closed: it answers nothing any more.
    pub fn forget(&self, connection: u64) {
        let mut state = self.lock();
        state.hosts.retain(|host| host.connection != connection);
        // Dropping a reply sender fails its call.
        state
            .pending
            .retain(|_, pending| pending.connection != connection);
    }

    /// Delivers a reply. Only the connection the call went to may answer it.
    pub fn reply(&self, connection: u64, call_id: u64, result: AppAppearanceResult) -> bool {
        let mut state = self.lock();
        match state.pending.get(&call_id) {
            Some(pending) if pending.connection == connection => {}
            _ => return false,
        }
        state
            .pending
            .remove(&call_id)
            .is_some_and(|pending| pending.reply.send(result).is_ok())
    }

    /// The connected apps, the one used last first.
    pub fn apps(&self) -> Vec<AppRef> {
        self.lock().hosts.iter().rev().map(app_ref).collect()
    }

    /// Sends `op` to `app` (the one used last when none is named) and waits
    /// for its answer.
    pub async fn call(
        &self,
        app: Option<&str>,
        op: AppAppearanceOp,
    ) -> Result<(AppRef, AppAppearanceResult), CallError> {
        let call_id = self.next_call.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, answer) = oneshot::channel();
        let (called, tx) = {
            let mut state = self.lock();
            // Every op so far is in version 1; an app that claims none of
            // them is never sent one.
            let mut hosts = state.hosts.iter().rev().filter(|host| host.version >= 1);
            let host = match app {
                Some(id) => hosts
                    .find(|host| app_id(host.connection) == id)
                    .ok_or(CallError::UnknownApp)?,
                None => hosts.next().ok_or(CallError::NoApp)?,
            };
            let (connection, called, tx) = (host.connection, app_ref(host), host.tx.clone());
            state.pending.insert(call_id, Pending { connection, reply });
            (called, tx)
        };
        // Whatever ends this call, its pending entry goes with it.
        let _waiting = Waiting {
            service: self,
            call_id,
        };
        let text = serde_json::to_string(&ServerFrame::AppAppearanceCall { call_id, op })
            .map_err(|_| CallError::AppGone)?;
        // One limit over both: a stalled connection's queue can be full too.
        let result = tokio::time::timeout(CALL_WAIT, async {
            tx.send(Outbound::Text(text))
                .await
                .map_err(|_| CallError::AppGone)?;
            answer.await.map_err(|_| CallError::AppGone)
        })
        .await
        .map_err(|_| CallError::TimedOut)??;
        Ok((called, result))
    }
}

fn app_ref(host: &Host) -> AppRef {
    AppRef {
        app: app_id(host.connection),
        name: host.name.clone(),
        platform: host.platform.clone(),
    }
}

/// Forgets a call's pending entry however the call ends.
struct Waiting<'a> {
    service: &'a AppAppearanceService,
    call_id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.service.lock().pending.remove(&self.call_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(words: &str) -> AppAppearanceResult {
        AppAppearanceResult::Err {
            message: words.into(),
        }
    }

    /// The id of the next call sent to an app.
    async fn next_call(rx: &mut mpsc::Receiver<Outbound>) -> u64 {
        let Some(Outbound::Text(text)) = rx.recv().await else {
            panic!("no call");
        };
        let ServerFrame::AppAppearanceCall { call_id, .. } = serde_json::from_str(&text).unwrap()
        else {
            panic!("not an appearance call: {text}");
        };
        call_id
    }

    fn names(service: &AppAppearanceService) -> Vec<String> {
        service.apps().into_iter().map(|app| app.name).collect()
    }

    #[tokio::test]
    async fn the_app_used_last_comes_first_and_a_background_one_never_takes_over() {
        let service = AppAppearanceService::new();
        let (tx, _rx) = mpsc::channel(4);
        service.host(1, "Desk\n", "linux", 1, true, tx.clone());
        service.host(2, "Phone", "ios", 1, false, tx.clone());
        assert_eq!(names(&service), ["Desk", "Phone"]);
        service.host(2, "Phone", "ios", 1, true, tx.clone());
        assert_eq!(names(&service), ["Phone", "Desk"]);
        // Saying so again from the background keeps its place.
        service.host(2, "Phone", "ios", 1, false, tx);
        assert_eq!(names(&service), ["Phone", "Desk"]);
        service.forget(2);
        assert_eq!(names(&service), ["Desk"]);
    }

    #[tokio::test]
    async fn a_reply_counts_only_from_the_app_the_call_went_to() {
        let service = AppAppearanceService::new();
        let (desk, mut desk_rx) = mpsc::channel(4);
        let (phone, _phone_rx) = mpsc::channel(4);
        service.host(1, "Desk", "linux", 1, true, desk);
        service.host(2, "Phone", "ios", 1, true, phone);
        let call = {
            let service = Arc::clone(&service);
            tokio::spawn(async move { service.call(Some("app-1"), AppAppearanceOp::Read).await })
        };
        let id = next_call(&mut desk_rx).await;
        assert!(!service.reply(2, id, refused("not mine")));
        assert!(service.reply(1, id, refused("mine")));
        let (app, result) = call.await.unwrap().unwrap();
        assert_eq!((app.app.as_str(), app.name.as_str()), ("app-1", "Desk"));
        assert_eq!(result, refused("mine"));
        assert!(!service.reply(1, id, refused("twice")));
    }

    #[tokio::test]
    async fn an_app_that_leaves_fails_its_calls() {
        let service = AppAppearanceService::new();
        assert_eq!(
            service.call(None, AppAppearanceOp::Read).await,
            Err(CallError::NoApp)
        );
        let (tx, mut rx) = mpsc::channel(4);
        service.host(1, "Desk", "linux", 1, true, tx);
        assert_eq!(
            service.call(Some("app-9"), AppAppearanceOp::Read).await,
            Err(CallError::UnknownApp)
        );
        let call = {
            let service = Arc::clone(&service);
            tokio::spawn(async move { service.call(None, AppAppearanceOp::Read).await })
        };
        next_call(&mut rx).await;
        service.forget(1);
        assert_eq!(call.await.unwrap(), Err(CallError::AppGone));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_app_times_out_and_its_late_reply_is_refused() {
        let service = AppAppearanceService::new();
        let (tx, mut rx) = mpsc::channel(4);
        service.host(1, "Phone", "ios", 1, true, tx);
        assert_eq!(
            service.call(None, AppAppearanceOp::Read).await,
            Err(CallError::TimedOut)
        );
        let id = next_call(&mut rx).await;
        assert!(!service.reply(1, id, refused("late")));
        assert!(service.lock().pending.is_empty());
    }
}
