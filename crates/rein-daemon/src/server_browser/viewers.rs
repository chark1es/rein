//! Live stills of a tab, per connection (ADR-283).
//!
//! The browser makes a still only when the page changed, and only while
//! somebody looks. Each connection gets the newest one once it has drawn the
//! ones before, so a slow link drops stills instead of queueing them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rein_protocol::{BinaryFrame, BinaryKind, ServerBrowserStreamEnd, ServerFrame};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::tab::Tab;
use crate::server::Outbound;

/// Stills one watch may have on their way.
const IN_FLIGHT: u64 = 2;

/// Watches one connection may hold.
const MAX_WATCHES: usize = 4;

struct Watching {
    permission: Option<crate::server::Permission>,
    task: JoinHandle<()>,
    drawn: watch::Sender<u64>,
    sent: Arc<AtomicU64>,
}

/// Every connection's watches.
#[derive(Default)]
pub struct Viewers {
    next: AtomicU32,
    watches: Mutex<HashMap<(u64, u32), Watching>>,
}

impl Viewers {
    fn lock(&self) -> MutexGuard<'_, HashMap<(u64, u32), Watching>> {
        self.watches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Watches `tab` for `connection`. `reply` writes the answer that names
    /// the stream; it is queued ahead of any still. `false` when the
    /// connection watches as many tabs as it may.
    pub async fn open(
        &self,
        connection: u64,
        tx: &mpsc::Sender<Outbound>,
        tab: &Arc<Tab>,
        reply: impl FnOnce(u32) -> Outbound,
    ) -> bool {
        // Register before waiting for the reply. A takeover or unwatch
        // during that wait must be able to cancel the pending viewer too.
        let (start, opened) = oneshot::channel::<()>();
        let stream = {
            let mut watches = self.lock();
            watches.retain(|_, watching| !watching.task.is_finished());
            if watches.keys().filter(|key| key.0 == connection).count() >= MAX_WATCHES {
                return false;
            }
            let stream = self.next.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            let (drawn, drew) = watch::channel(0);
            let sent = Arc::new(AtomicU64::new(0));
            let run = forward(stream, Arc::clone(tab), drew, Arc::clone(&sent), tx.clone());
            let permission = crate::server::current_permission();
            let task = tokio::spawn(crate::server::while_authorized(
                permission.clone(),
                async move {
                    if opened.await.is_ok() {
                        run.await;
                    }
                },
            ));
            watches.insert(
                (connection, stream),
                Watching {
                    permission,
                    task,
                    drawn,
                    sent,
                },
            );
            stream
        };
        if reply(stream).announce_stream(tx).await && !tx.is_closed() {
            let _ = start.send(());
        } else {
            self.stop(connection, stream);
        }
        true
    }

    /// `connection` drew stills up to `seq`. Credit for one not sent yet is
    /// ignored.
    pub fn drew(&self, connection: u64, stream: u32, seq: u64) {
        if let Some(watching) = self.lock().get(&(connection, stream))
            && seq <= watching.sent.load(Ordering::SeqCst)
        {
            if watching
                .permission
                .as_ref()
                .is_some_and(|grant| grant.check().is_err())
            {
                watching.task.abort();
                return;
            }
            watching.drawn.send_if_modified(|drawn| {
                let newer = seq > *drawn;
                *drawn = seq.max(*drawn);
                newer
            });
        }
    }

    /// Ends one watch.
    pub fn stop(&self, connection: u64, stream: u32) {
        if let Some(watching) = self.lock().remove(&(connection, stream)) {
            watching.task.abort();
        }
    }

    /// Ends every watch of `connection`.
    pub fn forget(&self, connection: u64) {
        self.lock().retain(|key, watching| {
            let gone = key.0 == connection;
            if gone {
                watching.task.abort();
            }
            !gone
        });
    }
}

/// Resolves when the tab ends.
async fn ended(tab: &Tab) -> ServerBrowserStreamEnd {
    let mut state = tab.follow();
    match state.wait_for(|state| state.ended.is_some()).await {
        Ok(state) => state.ended.unwrap_or(ServerBrowserStreamEnd::TabClosed),
        Err(_) => ServerBrowserStreamEnd::BrowserGone,
    }
}

async fn forward(
    stream: u32,
    tab: Arc<Tab>,
    mut drew: watch::Receiver<u64>,
    sent: Arc<AtomicU64>,
    tx: mpsc::Sender<Outbound>,
) {
    let reason = tokio::select! {
        biased;
        reason = ended(&tab) => reason,
        // The connection is gone.
        () = stills(stream, &tab, &mut drew, &sent, &tx) => return,
    };
    let frame = ServerFrame::ServerBrowserStreamEnded {
        stream_id: stream,
        reason,
    };
    if let Ok(text) = serde_json::to_string(&frame) {
        let _ = tx.send(Outbound::Text(text).for_watch()).await;
    }
}

async fn stills(
    stream: u32,
    tab: &Arc<Tab>,
    drew: &mut watch::Receiver<u64>,
    sent: &AtomicU64,
    tx: &mpsc::Sender<Outbound>,
) {
    let (_looking, mut shots) = tab.look();
    // What another viewer already sees counts as new to this one.
    shots.mark_changed();
    let mut count = 0u64;
    loop {
        if drew
            .wait_for(|drawn| count.saturating_sub(*drawn) < IN_FLIGHT)
            .await
            .is_err()
            || shots.changed().await.is_err()
        {
            return;
        }
        let Some(shot) = shots.borrow_and_update().clone() else {
            continue;
        };
        count += 1;
        sent.store(count, Ordering::SeqCst);
        let frame = BinaryFrame {
            kind: BinaryKind::BrowserFrame,
            stream_id: stream,
            seq: count,
            payload: shot.0.clone(),
        };
        if tx
            .send(Outbound::Binary(frame.encode()).for_watch())
            .await
            .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_browser::cdp::Cdp;
    use crate::server_browser::tab::NewTab;
    use rein_protocol::{BrowserActor, BrowserAppearance, ThreadId};
    use serde_json::json;
    use std::time::Duration;

    fn tab() -> (Arc<Tab>, tokio::io::DuplexStream) {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (reader, writer) = tokio::io::split(ours);
        let (cdp, _events) = Cdp::start(reader, writer);
        let tab = Tab::new(
            cdp,
            NewTab {
                id: "t".into(),
                thread: ThreadId::from("th".to_owned()),
                owner: BrowserActor::Person,
                profile: None,
                target: "target".into(),
                context: None,
                session: "s".into(),
                appearance: BrowserAppearance::System,
            },
        );
        (tab, theirs)
    }

    async fn still(rx: &mut mpsc::Receiver<Outbound>) -> (u64, Vec<u8>) {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(Outbound::Binary(bytes))) => {
                let frame = BinaryFrame::decode(&bytes).unwrap();
                assert_eq!(frame.kind, BinaryKind::BrowserFrame);
                (frame.seq, frame.payload)
            }
            other => panic!("no still: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_slow_viewer_skips_to_the_newest_still_and_hears_the_end() {
        let (tab, _browser) = tab();
        let viewers = Viewers::default();
        let (tx, mut rx) = mpsc::channel(16);
        assert!(
            viewers
                .open(7, &tx, &tab, |id| Outbound::Text(format!("stream {id}")))
                .await
        );
        assert!(matches!(rx.recv().await, Some(Outbound::Text(text)) if text == "stream 1"));
        // The first still can only be made once somebody looks.
        while !tab.looked_at() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tab.still(vec![1], &json!(1));
        assert_eq!(still(&mut rx).await, (1, vec![1]));
        tab.still(vec![2], &json!(1));
        assert_eq!(still(&mut rx).await, (2, vec![2]));
        // Two are on their way: the next ones wait, and only the last goes.
        tab.still(vec![3], &json!(1));
        tab.still(vec![4], &json!(1));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.is_empty());
        // Another connection's word, and credit for the future, count for
        // nothing.
        viewers.drew(8, 1, 2);
        viewers.drew(7, 1, 99);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.is_empty());
        viewers.drew(7, 1, 2);
        assert_eq!(still(&mut rx).await, (3, vec![4]));
        tab.change(|state| state.ended = Some(ServerBrowserStreamEnd::TabClosed));
        let Some(Outbound::Text(text)) = rx.recv().await else {
            panic!("no end");
        };
        assert!(text.contains("server_browser_stream_ended") && text.contains("tab_closed"));
    }
}
