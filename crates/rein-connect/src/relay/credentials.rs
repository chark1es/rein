//! The sign-in behind each live relay socket, and closing a socket once that
//! sign-in is revoked or runs out (ADR-218).
//!
//! A socket is authenticated once, at its upgrade, and re-checked once right
//! after it registers (ADR-127). After that a removed device, a sign-out and
//! a deleted account close it at once (`disconnect_devices`,
//! `disconnect_user`). Two ways a sign-in can end were missing:
//!
//! - a refresh token presented twice revokes its whole session family
//!   (ADR-011). That is the path for a copied token, and the copy's socket
//!   stayed up. The store now reports every revoked family
//!   ([`crate::store::Store::revoked_families`]) and the relay closes that
//!   family's sockets at once;
//! - a family that simply runs out (no refresh within its lifetime) or is
//!   revoked by a path that reports nothing. Every
//!   [`crate::config::Config::relay_credential_recheck_secs`] the relay reads
//!   every live socket's family in one batched query and closes those that
//!   are no longer live.
//!
//! Such a socket is closed by its own writer with close code
//! [`CREDENTIAL_CLOSE_CODE`], so its normal cleanup runs: its sessions end at
//! the other side and a daemon is recorded offline. A client reconnects as
//! after any drop and signs in again with a fresh token, or learns that its
//! sign-in is gone.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use uuid::Uuid;

use super::RelayHub;
use crate::store::Store;

/// WebSocket close code for "this socket's sign-in ended" (application range).
pub const CREDENTIAL_CLOSE_CODE: u16 = 4001;

/// How many families one recheck query asks about at most.
pub const RECHECK_BATCH: usize = 1_000;

/// Why a socket's sign-in ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialEnd {
    /// The session family was revoked (refresh-token reuse, or another
    /// revocation the store reported).
    Revoked,
    /// The periodic recheck found the family revoked or run out.
    Expired,
}

impl CredentialEnd {
    /// The close reason sent with [`CREDENTIAL_CLOSE_CODE`].
    pub fn reason(self) -> &'static str {
        match self {
            Self::Revoked => "credential_revoked",
            Self::Expired => "credential_expired",
        }
    }
}

/// One socket's sign-in.
#[derive(Debug)]
struct Watched {
    family_id: Uuid,
    ended: watch::Sender<Option<CredentialEnd>>,
}

/// The sign-in of every live socket, by connection.
///
/// Kept beside the peer table rather than in [`super::Peer`], so a socket
/// that is still registering can already be ended: a revocation that lands
/// between the upgrade's check and the registration is caught either here or
/// by the re-check after registering.
#[derive(Debug, Default)]
pub(super) struct CredentialBook {
    sockets: Mutex<HashMap<Uuid, Watched>>,
}

impl CredentialBook {
    fn sockets(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Watched>> {
        self.sockets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Keeps one socket's sign-in watched; dropping it stops the watch, however
/// the socket's task ends (returned, panicked or aborted).
#[derive(Debug)]
#[must_use = "the watch ends when this is dropped"]
pub struct CredentialWatch {
    hub: Arc<RelayHub>,
    connection: Uuid,
}

impl Drop for CredentialWatch {
    fn drop(&mut self) {
        self.hub.credentials.sockets().remove(&self.connection);
    }
}

impl RelayHub {
    /// Starts watching one socket's sign-in until the returned guard is
    /// dropped. The receiver turns `Some` once the family is revoked or runs
    /// out; the socket's writer then closes it.
    pub fn watch_credential(
        self: &Arc<Self>,
        connection: Uuid,
        family_id: Uuid,
    ) -> (CredentialWatch, watch::Receiver<Option<CredentialEnd>>) {
        let (ended, receiver) = watch::channel(None);
        self.credentials
            .sockets()
            .insert(connection, Watched { family_id, ended });
        (
            CredentialWatch {
                hub: Arc::clone(self),
                connection,
            },
            receiver,
        )
    }

    /// Ends every socket signed in under one of `families`. Returns how many
    /// it ended.
    pub fn end_families(&self, families: &[Uuid], why: CredentialEnd) -> usize {
        if families.is_empty() {
            return 0;
        }
        let families: HashSet<Uuid> = families.iter().copied().collect();
        let mut ended = 0;
        for watched in self.credentials.sockets().values() {
            if families.contains(&watched.family_id) && watched.ended.borrow().is_none() {
                watched.ended.send_replace(Some(why));
                ended += 1;
            }
        }
        ended
    }

    /// The session families of every live socket, each once.
    pub fn watched_families(&self) -> Vec<Uuid> {
        let families: HashSet<Uuid> = self
            .credentials
            .sockets()
            .values()
            .map(|watched| watched.family_id)
            .collect();
        families.into_iter().collect()
    }

    /// How many sockets' sign-ins are watched, for tests.
    pub fn watched_sockets(&self) -> usize {
        self.credentials.sockets().len()
    }
}

/// Resolves once `ended` turns `Some`, with why; never if its sender is gone.
pub(super) async fn credential_ended(
    ended: &mut watch::Receiver<Option<CredentialEnd>>,
) -> CredentialEnd {
    // The borrow is released before any further await.
    let seen = ended.wait_for(Option::is_some).await.map(|why| *why);
    match seen {
        Ok(why) => why.unwrap_or(CredentialEnd::Revoked),
        Err(_) => std::future::pending().await,
    }
}

/// Closes the sockets of every session family the store revokes, for as long
/// as the relay runs.
pub fn spawn_family_revocations(store: Store, relay: Arc<RelayHub>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let families = store.revoked_families().next().await;
            let ended = relay.end_families(&families, CredentialEnd::Revoked);
            if ended > 0 {
                tracing::info!(
                    sockets = ended,
                    "closed relay sockets whose session family was revoked"
                );
            }
        }
    })
}

/// Re-reads every live socket's sign-in now and ends those that are no longer
/// live. A database that cannot answer ends nothing: a blip must not drop
/// every socket on the relay, and the next round tries again. Returns how
/// many sockets it ended.
pub async fn recheck_credentials(store: &Store, relay: &RelayHub) -> usize {
    let families = relay.watched_families();
    let mut dead = Vec::new();
    for batch in families.chunks(RECHECK_BATCH) {
        match store.live_families(batch).await {
            Ok(live) => dead.extend(batch.iter().filter(|family| !live.contains(family))),
            Err(error) => {
                tracing::warn!(%error, "could not re-check relay sockets' sign-ins");
                return 0;
            }
        }
    }
    let ended = relay.end_families(&dead, CredentialEnd::Expired);
    if ended > 0 {
        tracing::info!(
            sockets = ended,
            "closed relay sockets whose sign-in was revoked or ran out"
        );
    }
    ended
}

/// Runs [`recheck_credentials`] every `every`; zero turns it off.
pub fn spawn_credential_recheck(
    store: Store,
    relay: Arc<RelayHub>,
    every: Duration,
) -> Option<tokio::task::JoinHandle<()>> {
    if every.is_zero() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            recheck_credentials(&store, &relay).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_families_sockets_end_and_each_once() {
        let hub = Arc::new(RelayHub::new());
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let (_first_watch, first) = hub.watch_credential(Uuid::now_v7(), a);
        let (_second_watch, second) = hub.watch_credential(Uuid::now_v7(), a);
        let (_other_watch, other) = hub.watch_credential(Uuid::now_v7(), b);
        assert_eq!(hub.watched_families().len(), 2);
        assert_eq!(hub.end_families(&[a], CredentialEnd::Revoked), 2);
        assert_eq!(*first.borrow(), Some(CredentialEnd::Revoked));
        assert_eq!(*second.borrow(), Some(CredentialEnd::Revoked));
        assert_eq!(*other.borrow(), None);
        // A socket already ending is not counted again, nor re-labelled.
        assert_eq!(hub.end_families(&[a], CredentialEnd::Expired), 0);
        assert_eq!(*first.borrow(), Some(CredentialEnd::Revoked));
    }

    #[test]
    fn a_forgotten_socket_is_no_longer_watched() {
        let hub = Arc::new(RelayHub::new());
        let connection = Uuid::now_v7();
        let family = Uuid::now_v7();
        let (watch, ended) = hub.watch_credential(connection, family);
        drop(watch);
        assert_eq!(hub.watched_sockets(), 0);
        assert_eq!(hub.end_families(&[family], CredentialEnd::Revoked), 0);
        assert_eq!(*ended.borrow(), None);
    }
}
