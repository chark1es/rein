//! What the phones were last told, kept across a restart (ADR-053, ADR-117).
//!
//! A phone keeps a thread's Live Update, or its request for the person, until
//! a later state replaces it. The daemon that restarts meanwhile still owes
//! that end, so the threads the phones show are a small file beside the
//! alert switch. It belongs to one sign-in: another account's phones were
//! told nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rein_protocol::ThreadId;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::remote::SessionIdentity;

/// The file's name, beside `agent-alerts.json`.
const SHOWN_FILE: &str = "agent-alerts-shown.json";

/// One thread the phones show as working or waiting for the person.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Shown {
    /// Its last turn finished into a wait: `completed` is owed once the wait
    /// ends (ADR-078).
    #[serde(default)]
    finish_owed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct File {
    /// Which sign-in's phones these are, hashed: the file names no account.
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    threads: BTreeMap<String, Shown>,
}

/// The threads the current sign-in's phones show live.
#[derive(Debug, Default)]
pub(super) struct ShownThreads {
    /// `None` keeps it in memory only.
    path: Option<PathBuf>,
    file: std::sync::Mutex<File>,
}

fn session_key(session: Option<&SessionIdentity>) -> Option<String> {
    session.map(|session| {
        let name = format!("{} {}", session.sync_session(), session.machine_id);
        hex::encode(sha2::Sha256::digest(name.as_bytes()))
    })
}

impl ShownThreads {
    /// Opens the file beside the alert switch at `settings`; an empty path
    /// keeps everything in memory. One that cannot be read starts empty.
    pub(super) fn beside(settings: &Path) -> Self {
        if settings.as_os_str().is_empty() {
            return Self::default();
        }
        let path = settings.with_file_name(SHOWN_FILE);
        let file = crate::atomic_file::read_json(&path)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "could not read what the phones were told");
                None
            })
            .unwrap_or_default();
        Self {
            path: Some(path),
            file: std::sync::Mutex::new(file),
        }
    }

    /// Changes the file, saving it only when something changed. A failed save
    /// costs at most one alert after a restart, so it is only logged.
    fn change(&self, change: impl FnOnce(&mut File)) {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = file.clone();
        change(&mut file);
        if *file == before {
            return;
        }
        let Some(path) = &self.path else {
            return;
        };
        let saved = serde_json::to_vec(&*file)
            .map_err(std::io::Error::other)
            .and_then(|bytes| crate::atomic_file::write_atomic(path, &bytes));
        if let Err(error) = saved {
            tracing::warn!(%error, path = %path.display(), "could not save what the phones were told");
        }
    }

    /// `session`'s phones were told the thread works or waits for the person.
    pub(super) fn show(&self, session: Option<&SessionIdentity>, thread_id: &ThreadId) {
        let session = session_key(session);
        self.change(|file| {
            if file.session != session {
                file.threads.clear();
                file.session = session;
            }
            file.threads
                .entry(thread_id.as_str().to_owned())
                .or_default();
        });
    }

    /// The phones were told the thread's end, or the person ended it.
    pub(super) fn forget(&self, thread_id: &ThreadId) {
        self.change(|file| {
            file.threads.remove(thread_id.as_str());
        });
    }

    /// Notes whether a shown thread's `completed` waits for its wait to end.
    pub(super) fn owe_finish(&self, thread_id: &ThreadId, owed: bool) {
        self.change(|file| {
            if let Some(shown) = file.threads.get_mut(thread_id.as_str()) {
                shown.finish_owed = owed;
            }
        });
    }

    /// Whether `session`'s phones show the thread.
    pub(super) fn shows(&self, session: Option<&SessionIdentity>, thread_id: &ThreadId) -> bool {
        let file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        file.threads.contains_key(thread_id.as_str()) && file.session == session_key(session)
    }

    /// Every thread `session`'s phones show, and whether its `completed`
    /// waits for a wait to end.
    pub(super) fn all(&self, session: Option<&SessionIdentity>) -> Vec<(ThreadId, bool)> {
        let file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if file.threads.is_empty() || file.session != session_key(session) {
            return Vec::new();
        }
        file.threads
            .iter()
            .map(|(thread, shown)| (ThreadId::new(thread), shown.finish_owed))
            .collect()
    }

    /// The switch went off: nothing is owed to anyone.
    pub(super) fn clear(&self) {
        self.change(|file| *file = File::default());
    }
}
