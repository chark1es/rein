//! The computer's name (ADR-141).
//!
//! The daemon owns it. It is kept in `<data_dir>/computer-name.json`, which
//! `reind name` writes too, so renaming works whether or not the daemon runs:
//! a running daemon reads the file within two seconds. Every connected client
//! hears the name from [`HostInventory`] (`hello` and `HostsChanged`), and the
//! machine's row on rein-connect keeps a copy, so a device can show and change
//! the name of a computer that is out of reach.
//!
//! The two copies are reconciled by [`reconcile`]:
//!
//! - A rename made on this computer (`reind name`, or an app that reached the
//!   daemon) is `pending` until rein-connect takes it, and it wins: the
//!   daemon pushes it whatever rein-connect says meanwhile.
//! - Otherwise a rein-connect name that differs from the one the two last
//!   agreed on (`synced`) was a rename made while this computer was out of
//!   reach, and the daemon takes it. A name equal to the host name is no
//!   name: the computer goes back to its host name.
//! - A rein-connect name equal to `synced` while this computer's name moved
//!   (its host name changed) is brought up to date by a push.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::hosts::HostInventory;
use crate::remote::ConnectClient;

/// The file in the data directory that holds the name.
pub const FILE: &str = "computer-name.json";

/// How often a running daemon looks for a name `reind name` wrote.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// How long a push rein-connect refused or could not take waits before the
/// next try. A rename made meanwhile tries at once.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// What the file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// The name a person gave this computer; `None` names it after its host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The name rein-connect had for this machine when the two last agreed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced: Option<String>,
    /// A rename made on this computer that rein-connect has not taken yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

impl Stored {
    /// The name the computer goes by: its own, or else `host_name`.
    pub fn effective(&self, host_name: &str) -> String {
        self.name.clone().unwrap_or_else(|| host_name.to_owned())
    }
}

/// The path of the name file in `data_dir`.
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// Reads the name file. A missing file is no name; a damaged one is an error,
/// so nothing overwrites it without saying so.
pub fn read(data_dir: &Path) -> anyhow::Result<Stored> {
    match std::fs::read(path(data_dir)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| anyhow::anyhow!("{} is damaged: {error}", path(data_dir).display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(error) => Err(anyhow::anyhow!(
            "could not read {}: {error}",
            path(data_dir).display()
        )),
    }
}

/// Writes the name file atomically.
pub fn write(data_dir: &Path, stored: &Stored) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let bytes = serde_json::to_vec_pretty(stored)?;
    crate::text_generation::write_atomic(&path(data_dir), &bytes)
        .map_err(|error| anyhow::anyhow!("could not save {}: {error}", path(data_dir).display()))
}

/// Names this computer as a person asked (`None`: after its host again) and
/// marks the rename for rein-connect. `reind name` uses this with the daemon
/// stopped or running; a running daemon picks the file up.
pub fn rename_on_disk(data_dir: &Path, name: Option<String>) -> anyhow::Result<Stored> {
    // A damaged file is replaced: the person is naming the computer now.
    let mut stored = read(data_dir).unwrap_or_default();
    stored.name = name;
    stored.pending = true;
    write(data_dir, &stored)?;
    Ok(stored)
}

/// What [`reconcile`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciled {
    /// The state to keep.
    pub stored: Stored,
    /// The name to give rein-connect, when it should change there.
    pub push: Option<String>,
}

/// Brings this computer's name and rein-connect's together (the rule is in the
/// module docs). `relay` is the machine's name on rein-connect.
pub fn reconcile(stored: &Stored, host_name: &str, relay: &str) -> Reconciled {
    let effective = stored.effective(host_name);
    if relay == effective {
        return Reconciled {
            stored: Stored {
                name: stored.name.clone(),
                synced: Some(relay.to_owned()),
                pending: false,
            },
            push: None,
        };
    }
    if stored.pending || stored.synced.as_deref() == Some(relay) {
        return Reconciled {
            stored: stored.clone(),
            push: Some(effective),
        };
    }
    // Renamed through rein-connect while this computer was out of reach. A
    // name this computer could not have been given (too long, a line break)
    // is not taken; the computer's own goes back instead.
    match rein_protocol::normalize_computer_name(relay) {
        Ok(Some(name)) => Reconciled {
            stored: Stored {
                name: (name != host_name).then_some(name),
                synced: Some(relay.to_owned()),
                pending: false,
            },
            push: None,
        },
        _ => Reconciled {
            stored: stored.clone(),
            push: Some(effective),
        },
    }
}

/// The daemon's keeper of the name: the file, the copy clients read, and the
/// push to rein-connect.
pub struct ComputerNames {
    data_dir: PathBuf,
    hosts: Arc<HostInventory>,
    state: Mutex<State>,
    wake: Notify,
}

struct State {
    stored: Stored,
    /// What this daemon last read from or wrote to the file, so a file
    /// `reind name` changed is told apart from one the daemon wrote.
    on_disk: Option<Stored>,
}

impl ComputerNames {
    /// Reads the name file and gives the host inventory its name. A damaged
    /// file is logged and left alone until a rename replaces it.
    pub fn load(data_dir: &Path, hosts: Arc<HostInventory>) -> Arc<Self> {
        let (stored, on_disk) = match read(data_dir) {
            Ok(stored) => (stored.clone(), Some(stored)),
            Err(error) => {
                tracing::warn!(%error, "ignoring the computer's name file");
                (Stored::default(), None)
            }
        };
        hosts.set_computer_name(stored.name.clone());
        Arc::new(Self {
            data_dir: data_dir.to_owned(),
            hosts,
            state: Mutex::new(State { stored, on_disk }),
            wake: Notify::new(),
        })
    }

    /// The name the computer goes by now.
    pub fn name(&self) -> String {
        self.hosts.computer_name()
    }

    /// Renames the computer (`None`: after its host again), as a person
    /// asked through an app. The name is already checked.
    pub fn rename(&self, name: Option<String>) -> anyhow::Result<()> {
        let mut state = self.lock();
        self.take_disk_changes(&mut state);
        let mut next = state.stored.clone();
        next.name = name;
        next.pending = true;
        write(&self.data_dir, &next)?;
        state.on_disk = Some(next.clone());
        state.stored = next;
        self.hosts.set_computer_name(state.stored.name.clone());
        drop(state);
        self.wake.notify_one();
        Ok(())
    }

    /// Takes a name `reind name` wrote since the daemon last looked. Returns
    /// whether there was one.
    pub fn reload(&self) -> bool {
        let mut state = self.lock();
        let changed = self.take_disk_changes(&mut state);
        let pending = state.stored.pending;
        drop(state);
        if changed && pending {
            self.wake.notify_one();
        }
        changed
    }

    /// Reconciles with the name rein-connect has for this machine: read from
    /// the machine list when the relay connects, or pushed when a device
    /// renamed it there.
    pub fn relay_name(&self, relay: &str) {
        let mut state = self.lock();
        self.take_disk_changes(&mut state);
        let reconciled = reconcile(&state.stored, self.hosts.local_name(), relay);
        if reconciled.stored != state.stored {
            if let Err(error) = write(&self.data_dir, &reconciled.stored) {
                // Kept in memory: the next reconcile writes it again.
                tracing::warn!(%error, "could not save the computer's name");
            } else {
                state.on_disk = Some(reconciled.stored.clone());
            }
            if reconciled.stored.name != state.stored.name {
                tracing::info!(name = %relay, "took this computer's name from rein-connect");
            }
            state.stored = reconciled.stored;
            self.hosts.set_computer_name(state.stored.name.clone());
        }
        let push = reconciled.push.is_some() && !state.stored.pending;
        if push {
            // The two disagree and nothing here is waiting: mark it so the
            // push below is retried until rein-connect takes it.
            state.stored.pending = true;
        }
        drop(state);
        if reconciled.push.is_some() {
            self.wake.notify_one();
        }
    }

    /// The name to give rein-connect, when one is waiting.
    fn waiting(&self) -> Option<String> {
        let state = self.lock();
        state
            .stored
            .pending
            .then(|| state.stored.effective(self.hosts.local_name()))
    }

    /// Records that rein-connect took `sent` and now calls the machine
    /// `recorded`. A rename made while the push was out stays waiting.
    fn pushed(&self, sent: &str, recorded: &str) {
        let mut state = self.lock();
        self.take_disk_changes(&mut state);
        if state.stored.effective(self.hosts.local_name()) != sent {
            return;
        }
        let mut next = state.stored.clone();
        next.pending = false;
        next.synced = Some(recorded.to_owned());
        if next == state.stored {
            return;
        }
        match write(&self.data_dir, &next) {
            Ok(()) => state.on_disk = Some(next.clone()),
            Err(error) => tracing::warn!(%error, "could not save the computer's name"),
        }
        state.stored = next;
    }

    /// Takes the file's content when someone other than this daemon changed
    /// it. Returns whether the name state changed.
    fn take_disk_changes(&self, state: &mut State) -> bool {
        let Ok(disk) = read(&self.data_dir) else {
            return false;
        };
        if state.on_disk.as_ref() == Some(&disk) {
            return false;
        }
        state.on_disk = Some(disk.clone());
        if disk == state.stored {
            return false;
        }
        state.stored = disk;
        self.hosts.set_computer_name(state.stored.name.clone());
        true
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Follows `reind name` and gives rein-connect each rename made here.
    /// Nothing is sent while signed out; a refused push is tried again after
    /// a minute, or at once on the next rename.
    pub async fn run(self: Arc<Self>, client: Arc<ConnectClient>) {
        let mut ticker = tokio::time::interval(WATCH_EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut retry_at: Option<(tokio::time::Instant, String)> = None;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = self.wake.notified() => {}
            }
            self.reload();
            if !client.is_logged_in() {
                continue;
            }
            let Some(name) = self.waiting() else {
                retry_at = None;
                continue;
            };
            if let Some((at, failed)) = &retry_at
                && *failed == name
                && tokio::time::Instant::now() < *at
            {
                continue;
            }
            match client.rename_machine(&name).await {
                Ok(renamed) => {
                    retry_at = None;
                    tracing::info!(name = %renamed.name, "rein-connect has this computer's name");
                    self.pushed(&name, &renamed.name);
                }
                Err(error) => {
                    tracing::debug!(%error, "could not give rein-connect this computer's name");
                    retry_at = Some((tokio::time::Instant::now() + RETRY_AFTER, name));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(name: Option<&str>, synced: Option<&str>, pending: bool) -> Stored {
        Stored {
            name: name.map(str::to_owned),
            synced: synced.map(str::to_owned),
            pending,
        }
    }

    #[test]
    fn agreeing_names_are_marked_in_step() {
        let out = reconcile(&stored(Some("Studio"), None, true), "box", "Studio");
        assert_eq!(out.stored, stored(Some("Studio"), Some("Studio"), false));
        assert_eq!(out.push, None);
        // An unnamed computer whose machine carries the host name.
        let out = reconcile(&Stored::default(), "box", "box");
        assert_eq!(out.stored, stored(None, Some("box"), false));
        assert_eq!(out.push, None);
    }

    #[test]
    fn a_rename_made_here_wins_over_one_made_through_rein_connect() {
        let out = reconcile(&stored(Some("Studio"), Some("box"), true), "box", "Desk");
        assert_eq!(out.stored, stored(Some("Studio"), Some("box"), true));
        assert_eq!(out.push.as_deref(), Some("Studio"));
        // Going back to the host name is a rename too.
        let out = reconcile(&stored(None, Some("Studio"), true), "box", "Studio");
        assert_eq!(out.push.as_deref(), Some("box"));
    }

    #[test]
    fn a_rename_made_through_rein_connect_while_away_is_taken() {
        let out = reconcile(
            &stored(Some("Studio"), Some("Studio"), false),
            "box",
            "Desk",
        );
        assert_eq!(out.stored, stored(Some("Desk"), Some("Desk"), false));
        assert_eq!(out.push, None);
        // A computer named before this existed (`reind login --name`).
        let out = reconcile(&Stored::default(), "box", "Desk");
        assert_eq!(out.stored, stored(Some("Desk"), Some("Desk"), false));
    }

    #[test]
    fn the_host_name_from_rein_connect_clears_the_name() {
        let out = reconcile(&stored(Some("Studio"), Some("Studio"), false), "box", "box");
        assert_eq!(out.stored, stored(None, Some("box"), false));
        assert_eq!(out.push, None);
    }

    #[test]
    fn a_stale_rein_connect_name_is_brought_up_to_date() {
        // The host was renamed; rein-connect still has the old host name.
        let out = reconcile(&stored(None, Some("old-box"), false), "new-box", "old-box");
        assert_eq!(out.push.as_deref(), Some("new-box"));
    }

    #[test]
    fn a_name_this_computer_could_not_have_is_not_taken() {
        let long = "x".repeat(rein_protocol::COMPUTER_NAME_MAX_CHARS + 1);
        let out = reconcile(&stored(Some("Studio"), Some("Studio"), false), "box", &long);
        assert_eq!(out.stored.name.as_deref(), Some("Studio"));
        assert_eq!(out.push.as_deref(), Some("Studio"));
    }

    fn inventory() -> Arc<HostInventory> {
        Arc::new(
            HostInventory::detect(Arc::new(crate::harnesses::StaticHarnessCatalog::new()))
                .with_local(rein_protocol::HostId::new("host_box"), "box"),
        )
    }

    #[test]
    fn the_name_survives_a_restart_and_reaches_the_host_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = inventory();
        let names = ComputerNames::load(dir.path(), Arc::clone(&hosts));
        assert_eq!(names.name(), "box");
        let mut changes = hosts.subscribe();
        names.rename(Some("Studio".into())).unwrap();
        assert_eq!(hosts.computer_name(), "Studio");
        assert!(changes.try_recv().is_ok(), "clients are told");
        assert_eq!(names.waiting().as_deref(), Some("Studio"));

        // A new daemon on the same data directory.
        let hosts = inventory();
        let names = ComputerNames::load(dir.path(), Arc::clone(&hosts));
        assert_eq!(hosts.computer_name(), "Studio");
        assert_eq!(names.waiting().as_deref(), Some("Studio"), "still to push");

        names.pushed("Studio", "Studio");
        assert_eq!(names.waiting(), None);
        assert_eq!(
            read(dir.path()).unwrap(),
            stored(Some("Studio"), Some("Studio"), false)
        );

        // Back to the host name.
        names.rename(None).unwrap();
        assert_eq!(hosts.computer_name(), "box");
        assert_eq!(names.waiting().as_deref(), Some("box"));
    }

    #[test]
    fn a_name_the_cli_wrote_reaches_a_running_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = inventory();
        let names = ComputerNames::load(dir.path(), Arc::clone(&hosts));
        rename_on_disk(dir.path(), Some("Big box".into())).unwrap();
        assert!(names.reload());
        assert_eq!(hosts.computer_name(), "Big box");
        assert_eq!(names.waiting().as_deref(), Some("Big box"));
        assert!(!names.reload(), "read once");
    }

    #[test]
    fn a_push_that_raced_a_rename_leaves_the_rename_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let names = ComputerNames::load(dir.path(), inventory());
        names.rename(Some("One".into())).unwrap();
        names.rename(Some("Two".into())).unwrap();
        names.pushed("One", "One");
        assert_eq!(names.waiting().as_deref(), Some("Two"));
    }

    #[test]
    fn a_relay_rename_is_taken_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = inventory();
        let names = ComputerNames::load(dir.path(), Arc::clone(&hosts));
        names.relay_name("box");
        assert_eq!(names.waiting(), None);
        names.relay_name("Desk");
        assert_eq!(hosts.computer_name(), "Desk");
        assert_eq!(names.waiting(), None, "nothing to push back");
        assert_eq!(read(dir.path()).unwrap().name.as_deref(), Some("Desk"));
    }

    #[test]
    fn a_damaged_file_is_left_until_a_rename_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(dir.path()), b"{not json").unwrap();
        let hosts = inventory();
        let names = ComputerNames::load(dir.path(), Arc::clone(&hosts));
        assert_eq!(hosts.computer_name(), "box");
        assert!(!names.reload());
        assert!(read(dir.path()).is_err(), "left as it was");
        names.rename(Some("Studio".into())).unwrap();
        assert_eq!(read(dir.path()).unwrap().name.as_deref(), Some("Studio"));
    }
}
