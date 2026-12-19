//! Private secret cards (ADR-151).
//!
//! An agent rein runs calls `request_secret`; the thread shows a card; the
//! person types the values on any of their devices. A value can only exist in
//! three places: the end-to-end encrypted client connection (or this
//! computer's own loopback socket, authenticated with the local token), this
//! daemon's memory, and one owner-only file in a private folder. The journal
//! records the card's label and outcome only, the protocol never sends a
//! value back out, and no log line names one.
//!
//! A value from a field the agent marked secret is also kept in memory for
//! as long as its file lives, so the transcript of the asking thread and its
//! subagents can redact it if a command or the agent prints it
//! ([`DeliveredValues::redact_in`]). Files last a day; a sweep deletes them,
//! retrying any it could not, and a daemon restart reads the live ones back
//! so redaction survives it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use rein_protocol::{
    ProtoError, ProtoErrorCode, SecretAnswer, SecretRequestField, SecretRequestStatus,
    SecretValues, ThreadId, TurnId,
};
use tokio::sync::{oneshot, watch};
use zeroize::Zeroizing;

/// How long a delivered file (and its redaction) lives.
pub const FILE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The directory, inside the data directory, that holds delivered files.
pub const FILES_DIR: &str = "secret-files";

/// Values shorter than this are not redacted from echoes: a three-character
/// value would blank out ordinary words. The card and docs say so.
pub const MIN_REDACTED_LEN: usize = 4;

/// The largest single value a card takes.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

/// How long the outcome of a call with a `client_request_id` is remembered,
/// so a retried call in the same turn gets the same files instead of a
/// second card.
const RETRY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The longest thread id a file name records, hex-encoded.
const MAX_SCOPE_HEX: usize = 512;

/// What the waiting tool call hears.
#[derive(Debug)]
pub enum Answered {
    /// The values were written; one file per field name.
    Saved(BTreeMap<String, PathBuf>),
    /// The person declined.
    Declined,
}

/// An answer, with the card it settled.
#[derive(Debug)]
pub struct AnsweredCard {
    /// The thread whose agent asked.
    pub thread_id: ThreadId,
    /// The parent thread that shows the same card, for a subagent's card.
    pub mirror: Option<ThreadId>,
    /// What the agent was told.
    pub answered: Answered,
}

/// The outcome a retried call is given again.
#[derive(Clone, Debug)]
pub enum Remembered {
    /// The files the first call returned.
    Saved(BTreeMap<String, PathBuf>),
    /// The person declined.
    Declined,
}

/// How a call that holds a retry key ended, for calls with the same key that
/// joined it while it waited.
#[derive(Clone, Debug)]
pub enum Shared {
    /// The files the call returned.
    Saved(BTreeMap<String, PathBuf>),
    /// The person declined.
    Declined,
    /// The card ended without an answer.
    Ended(SecretRequestStatus),
}

/// Why an answer was refused. None of these carry a value.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AnswerError {
    /// No card with that id is waiting in that thread.
    #[error("this secret request is no longer waiting")]
    NotWaiting,
    /// The answer names other fields than the card asked for.
    #[error(
        "this answer does not match the fields the card asks for; update the app and try again"
    )]
    FieldsMismatch,
    /// A value is blank.
    #[error("every field needs a value")]
    Empty,
    /// A value is too large.
    #[error("a value is larger than 64 KiB")]
    TooLarge,
    /// The agent stopped waiting while the answer was on its way.
    #[error("the agent that asked has stopped, so this secret was not saved")]
    AgentStopped,
    /// The file could not be written.
    #[error("could not save the secret on this computer")]
    Storage,
    /// The secret files folder could not be opened safely when the daemon
    /// started, so this computer takes no secrets.
    #[error("this computer cannot keep secrets: its secret files folder is not private")]
    FolderUnavailable,
}

impl From<AnswerError> for ProtoError {
    fn from(error: AnswerError) -> Self {
        let (code, hint) = match error {
            AnswerError::NotWaiting | AnswerError::AgentStopped => (
                ProtoErrorCode::NotFound,
                "Ask the agent to request it again if it still needs it.",
            ),
            AnswerError::FieldsMismatch | AnswerError::Empty | AnswerError::TooLarge => (
                ProtoErrorCode::InvalidRequest,
                "Check the values and save again.",
            ),
            AnswerError::Storage => (
                ProtoErrorCode::Internal,
                "Check the disk on this computer and try again.",
            ),
            AnswerError::FolderUnavailable => (
                ProtoErrorCode::Internal,
                "Settings → Secrets on that computer says why; fix the folder and restart rein.",
            ),
        };
        ProtoError::new(code, error.to_string(), hint)
    }
}

/// One delivered file.
struct Delivered {
    /// The value, for a field the agent marked secret; `None` for a plain
    /// field, which is never redacted.
    value: Option<Zeroizing<String>>,
    /// The thread family the value is redacted in: the asking thread, or its
    /// parent for a subagent. `None` only for a file an older build wrote,
    /// which is redacted everywhere.
    scope: Option<ThreadId>,
    path: PathBuf,
    /// When the file is due for deletion. It stays tracked, and its value
    /// redacted, until the deletion succeeds or the file is gone.
    expires_at: SystemTime,
    /// A secret file that could not be read back (Windows refuses while a
    /// process holds it): each sweep tries to read it again, so its value is
    /// redacted as soon as it can be, and then to delete it.
    unread: bool,
}

/// Files handed to agents in the last day, and the secret values in them.
#[derive(Default)]
pub struct DeliveredValues {
    values: RwLock<Vec<Delivered>>,
    /// When a secret value of each scope (`None`: every scope) last stopped
    /// being masked, because its file was gone.
    dropped: RwLock<HashMap<Option<ThreadId>, SystemTime>>,
}

impl DeliveredValues {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Vec<Delivered>> {
        self.values
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<Delivered>> {
        self.values
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn collect(&self, keep: impl Fn(&Delivered) -> bool) -> Vec<Zeroizing<String>> {
        let mut values: Vec<Zeroizing<String>> = self
            .read()
            .iter()
            .filter(|delivered| keep(delivered))
            .filter_map(|delivered| delivered.value.clone())
            .filter(|value| value.len() >= MIN_REDACTED_LEN)
            .collect();
        // Longest first, so a value that contains another is removed whole.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup_by(|a, b| a.as_str() == b.as_str());
        values
    }

    /// The secret values redacted in `scope`'s transcripts, longest first.
    pub fn values_in(&self, scope: &ThreadId) -> Vec<Zeroizing<String>> {
        self.collect(|delivered| delivered.scope.as_ref().is_none_or(|own| own == scope))
    }

    /// `text` with every secret value of `scope` replaced by `[redacted]`.
    pub fn redact_in<'a>(&self, scope: &ThreadId, text: &'a str) -> Cow<'a, str> {
        rein_mcp::references::redact_values(&self.values_in(scope), text)
    }

    /// `text` with every secret value of any thread replaced by
    /// `[redacted]`: what an outside reader sees.
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.is_empty() {
            return Cow::Borrowed(text);
        }
        rein_mcp::references::redact_values(&self.collect(|_| true), text)
    }

    /// Whether no secret value is held.
    pub fn is_empty(&self) -> bool {
        !self
            .read()
            .iter()
            .any(|delivered| delivered.value.is_some())
    }

    /// How many delivered files are on disk.
    pub fn count(&self) -> usize {
        self.read().len()
    }

    fn add(&self, delivered: Delivered) {
        self.write().push(delivered);
    }

    /// The files due for deletion.
    fn due(&self, now: SystemTime) -> Vec<PathBuf> {
        self.read()
            .iter()
            .filter(|delivered| delivered.expires_at <= now)
            .map(|delivered| delivered.path.clone())
            .collect()
    }

    /// Stops tracking `path`: its file is gone.
    fn forget(&self, path: &Path) {
        let mut dropped = Vec::new();
        self.write().retain(|delivered| {
            let keep = delivered.path != path;
            if !keep && delivered.value.is_some() {
                dropped.push(delivered.scope.clone());
            }
            keep
        });
        if !dropped.is_empty() {
            let now = SystemTime::now();
            let mut at = self
                .dropped
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for scope in dropped {
                at.insert(scope, now);
            }
        }
    }

    /// When a secret value masked in `scope` last stopped being masked, if
    /// one ever did in this daemon's life. Text written before then may hold
    /// it, so a copy of that text made now is not known to be clean.
    pub fn dropped_in(&self, scope: &ThreadId) -> Option<SystemTime> {
        let dropped = self
            .dropped
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let own = dropped.get(&Some(scope.clone())).copied();
        let any = dropped.get(&None).copied();
        own.max(any)
    }

    /// Reads again every secret file that could not be read before, so its
    /// value is redacted from now on.
    fn retry_unread(&self) {
        let unread: Vec<PathBuf> = self
            .read()
            .iter()
            .filter(|delivered| delivered.unread)
            .map(|delivered| delivered.path.clone())
            .collect();
        for path in unread {
            if let Ok(value) = std::fs::read_to_string(&path) {
                let value = Zeroizing::new(value);
                for delivered in self.write().iter_mut() {
                    if delivered.path == path {
                        delivered.value = Some(value.clone());
                        delivered.unread = false;
                    }
                }
            }
        }
    }

    /// Marks `path` due now, so the next sweep retries its deletion.
    fn mark_due(&self, path: &Path) {
        let now = SystemTime::now();
        for delivered in self.write().iter_mut() {
            if delivered.path == path {
                delivered.expires_at = now;
            }
        }
    }
}

struct Pending {
    thread_id: ThreadId,
    mirror: Option<ThreadId>,
    scope: ThreadId,
    /// Each field's name, and whether the agent marked it secret.
    fields: Vec<(String, bool)>,
    answer: oneshot::Sender<Answered>,
}

type KeyMap = HashMap<(ThreadId, String), KeyState>;

enum KeyState {
    /// A call with this key waits on its card in `turn_id`.
    Waiting {
        turn_id: TurnId,
        done: watch::Receiver<Option<Shared>>,
    },
    /// A call with this key got an answer in `turn_id`.
    Done {
        turn_id: TurnId,
        at: Instant,
        outcome: Remembered,
    },
}

/// What a call with a retry key gets when it arrives.
pub enum Reserved {
    /// The key is now this call's until it finishes.
    Fresh(KeyTicket),
    /// An earlier call in this turn got this outcome.
    Recalled(Remembered),
    /// A call in this turn is still waiting on its card: wait for it.
    Joined(watch::Receiver<Option<Shared>>),
}

/// Holds a retry key while its call waits. Dropping it unfinished frees the
/// key and tells joined calls the card ended.
pub struct KeyTicket {
    keys: Arc<Mutex<KeyMap>>,
    key: (ThreadId, String),
    turn_id: TurnId,
    done: Option<watch::Sender<Option<Shared>>>,
}

impl KeyTicket {
    /// Ends the call: an answer is remembered for retries in the same turn,
    /// and every joined call hears how it ended.
    pub fn finish(mut self, outcome: Shared) {
        let mut keys = lock(&self.keys);
        let remembered = match &outcome {
            Shared::Saved(files) => Some(Remembered::Saved(files.clone())),
            Shared::Declined => Some(Remembered::Declined),
            Shared::Ended(_) => None,
        };
        match remembered {
            Some(outcome) => {
                keys.insert(
                    self.key.clone(),
                    KeyState::Done {
                        turn_id: self.turn_id.clone(),
                        at: Instant::now(),
                        outcome,
                    },
                );
            }
            None => {
                keys.remove(&self.key);
            }
        }
        drop(keys);
        if let Some(done) = self.done.take() {
            let _ = done.send(Some(outcome));
        }
    }
}

impl Drop for KeyTicket {
    fn drop(&mut self) {
        if self.done.is_none() {
            return;
        }
        let mut keys = lock(&self.keys);
        if matches!(
            keys.get(&self.key),
            Some(KeyState::Waiting { turn_id, .. }) if turn_id == &self.turn_id
        ) {
            keys.remove(&self.key);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The daemon's secret cards and delivered files.
pub struct SecretRequests {
    dir: PathBuf,
    /// Why the folder could not be opened safely at start, when it could
    /// not: this computer then opens no cards and takes no answers, and
    /// Settings → Secrets says why. Everything else keeps working.
    unavailable: Option<String>,
    delivered: Arc<DeliveredValues>,
    pending: Mutex<HashMap<String, Pending>>,
    keys: Arc<Mutex<KeyMap>>,
}

impl SecretRequests {
    /// Opens the private `secret-files` folder for `data_dir`, deletes what
    /// expired and reads the live values back for redaction.
    ///
    /// The folder is refused if it is a link or junction, or (on Unix) owned
    /// by someone else; it is made owner-only before anything is written.
    pub fn open(data_dir: &Path) -> std::io::Result<Arc<Self>> {
        let dir = files_dir(data_dir);
        open_private_dir(&dir)?;
        let service = Arc::new(Self {
            dir,
            unavailable: None,
            delivered: Arc::new(DeliveredValues::default()),
            pending: Mutex::new(HashMap::new()),
            keys: Arc::new(Mutex::new(HashMap::new())),
        });
        service.load();
        Ok(service)
    }

    /// [`Self::open`], or, when the folder cannot be opened safely, a
    /// service that keeps no secrets and says why. A folder problem fails
    /// closed for secrets only: the daemon still starts (ADR-151).
    pub fn open_or_unavailable(data_dir: &Path) -> Arc<Self> {
        match Self::open(data_dir) {
            Ok(service) => service,
            Err(error) => {
                tracing::warn!(%error, "secret cards are off on this computer");
                Arc::new(Self {
                    dir: files_dir(data_dir),
                    unavailable: Some(error.to_string()),
                    delivered: Arc::new(DeliveredValues::default()),
                    pending: Mutex::new(HashMap::new()),
                    keys: Arc::new(Mutex::new(HashMap::new())),
                })
            }
        }
    }

    /// Why this computer keeps no secrets, when it does not.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// Reads back the files a previous run left. Only regular files with a
    /// name this module writes are touched; anything else is left alone.
    fn load(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(parsed) = name.to_str().and_then(parse_file_name) else {
                continue;
            };
            // The entry itself, never what a link points at.
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.file_type().is_file() || is_reparse_point(&meta) {
                continue;
            }
            let path = entry.path();
            let expires_at = meta
                .modified()
                .map(|modified| modified + FILE_TTL)
                .unwrap_or(now);
            let live = !parsed.partial && expires_at > now;
            if !live && remove_quietly(&path) {
                continue;
            }
            // Live, or due but not deletable yet: tracked (and its value
            // redacted) until a later sweep removes it.
            // A secret file that cannot be read is no use to an agent:
            // deleted now, or, when that fails too (Windows, while a process
            // holds it), kept tracked and retried by every sweep: read again
            // for redaction, then deleted.
            let (value, unread, live) = match parsed.kind {
                FileKind::Plain => (None, false, live),
                FileKind::Secret(_) | FileKind::Unscoped => match std::fs::read_to_string(&path) {
                    Ok(value) => (Some(Zeroizing::new(value)), false, live),
                    Err(_) if remove_quietly(&path) => continue,
                    Err(_) => (None, true, false),
                },
            };
            self.delivered.add(Delivered {
                value,
                scope: match parsed.kind {
                    FileKind::Secret(scope) => Some(scope),
                    FileKind::Plain | FileKind::Unscoped => None,
                },
                path,
                expires_at: if live { expires_at } else { now },
                unread,
            });
        }
    }

    /// The redaction set, shared with the daemon's redactor.
    pub fn delivered(&self) -> Arc<DeliveredValues> {
        Arc::clone(&self.delivered)
    }

    /// Where the files live.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        lock(&self.pending)
    }

    /// Takes a retry key for a call in `turn_id`, atomically: the first call
    /// owns it until it finishes, a second call in the same turn waits for
    /// the first, and an answer is reused only within the turn that got it.
    pub fn reserve(&self, thread_id: &ThreadId, turn_id: &TurnId, key: &str) -> Reserved {
        let mut keys = lock(&self.keys);
        keys.retain(|_, state| match state {
            KeyState::Done { at, .. } => at.elapsed() < RETRY_TTL,
            KeyState::Waiting { .. } => true,
        });
        let slot = (thread_id.clone(), key.to_owned());
        match keys.get(&slot) {
            Some(KeyState::Waiting {
                turn_id: waiting,
                done,
            }) if waiting == turn_id => return Reserved::Joined(done.clone()),
            Some(KeyState::Done {
                turn_id: answered,
                outcome,
                ..
            }) if answered == turn_id && still_there(outcome) => {
                return Reserved::Recalled(outcome.clone());
            }
            _ => {}
        }
        let (done, receiver) = watch::channel(None);
        keys.insert(
            slot.clone(),
            KeyState::Waiting {
                turn_id: turn_id.clone(),
                done: receiver,
            },
        );
        Reserved::Fresh(KeyTicket {
            keys: Arc::clone(&self.keys),
            key: slot,
            turn_id: turn_id.clone(),
            done: Some(done),
        })
    }

    /// Starts waiting for an answer to `request_id`, asked in `thread_id`.
    ///
    /// `mirror` is the parent thread that shows the same card for a
    /// subagent; an answer from either reaches this agent. `scope` is the
    /// thread family whose transcripts redact the secret values.
    pub fn register(
        &self,
        thread_id: &ThreadId,
        mirror: Option<ThreadId>,
        scope: ThreadId,
        request_id: &str,
        fields: &[SecretRequestField],
    ) -> oneshot::Receiver<Answered> {
        let (answer, receiver) = oneshot::channel();
        self.pending().insert(
            request_id.to_owned(),
            Pending {
                thread_id: thread_id.clone(),
                mirror,
                scope,
                fields: fields
                    .iter()
                    .map(|field| (field.name.clone(), field.secret))
                    .collect(),
                answer,
            },
        );
        receiver
    }

    /// Stops waiting. True when the card was still waiting, so the caller
    /// owns its ending; false when an answer already took it.
    pub fn withdraw(&self, request_id: &str) -> bool {
        self.pending().remove(request_id).is_some()
    }

    /// Whether `request_id` is waiting and shown in `thread_id`.
    pub fn is_waiting(&self, thread_id: &ThreadId, request_id: &str) -> bool {
        self.pending()
            .get(request_id)
            .is_some_and(|pending| pending.shown_in(thread_id))
    }

    /// Takes the person's answer: writes the values and wakes the agent.
    ///
    /// The values are checked and written before the agent hears anything,
    /// so a failure leaves the card waiting for another try.
    pub fn answer(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
        answer: SecretAnswer,
    ) -> Result<AnsweredCard, AnswerError> {
        if self.unavailable.is_some() {
            return Err(AnswerError::FolderUnavailable);
        }
        let values = match answer {
            SecretAnswer::Decline => None,
            SecretAnswer::Save { values } => Some(values),
        };
        // Check against the waiting card without taking it yet.
        let (fields, scope) = {
            let pending = self.pending();
            let card = pending
                .get(request_id)
                .filter(|card| card.shown_in(thread_id))
                .ok_or(AnswerError::NotWaiting)?;
            (card.fields.clone(), card.scope.clone())
        };
        let values = values.map(|values| checked(&fields, values)).transpose()?;
        let written = values
            .map(|values| self.write_files(&scope, &fields, &values))
            .transpose()?;
        let Some(card) = self
            .pending()
            .remove(request_id)
            .filter(|card| card.shown_in(thread_id))
        else {
            // The card ended while the files were written.
            if let Some(written) = &written {
                self.discard(written);
            }
            return Err(AnswerError::NotWaiting);
        };
        let answered = match &written {
            Some(files) => Answered::Saved(files.clone()),
            None => Answered::Declined,
        };
        let echo = match &answered {
            Answered::Saved(files) => Answered::Saved(files.clone()),
            Answered::Declined => Answered::Declined,
        };
        if card.answer.send(answered).is_err() {
            if let Some(written) = &written {
                self.discard(written);
            }
            return Err(AnswerError::AgentStopped);
        }
        Ok(AnsweredCard {
            thread_id: card.thread_id,
            mirror: card.mirror,
            answered: echo,
        })
    }

    fn write_files(
        &self,
        scope: &ThreadId,
        fields: &[(String, bool)],
        values: &BTreeMap<String, Zeroizing<String>>,
    ) -> Result<BTreeMap<String, PathBuf>, AnswerError> {
        open_private_dir(&self.dir).map_err(|error| {
            tracing::warn!(kind = ?error.kind(), "the secret files folder is not private");
            AnswerError::Storage
        })?;
        let mut written = BTreeMap::new();
        for (name, value) in values {
            let secret = fields
                .iter()
                .find(|(field, _)| field == name)
                .is_none_or(|(_, secret)| *secret);
            let file = file_name(rand::random::<u128>(), secret.then_some(scope));
            match write_private_file(&self.dir, &file, value) {
                Ok(path) => {
                    self.delivered.add(Delivered {
                        value: secret.then(|| value.clone()),
                        scope: Some(scope.clone()),
                        path: path.clone(),
                        expires_at: SystemTime::now() + FILE_TTL,
                        unread: false,
                    });
                    written.insert(name.clone(), path);
                }
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "could not write a secret file");
                    // A partial file the failed write could not delete may
                    // hold some of the value: tracked, redacted and retried
                    // like any other, never forgotten.
                    let partial = self.dir.join(partial_name(&file));
                    if std::fs::symlink_metadata(&partial).is_ok() {
                        self.delivered.add(Delivered {
                            value: secret.then(|| value.clone()),
                            scope: Some(scope.clone()),
                            path: partial,
                            expires_at: SystemTime::now(),
                            unread: false,
                        });
                    }
                    self.discard(&written);
                    return Err(AnswerError::Storage);
                }
            }
        }
        Ok(written)
    }

    /// Deletes files an answer wrote but nobody took. One that cannot be
    /// deleted now stays tracked and redacted, and the sweep retries it.
    fn discard(&self, files: &BTreeMap<String, PathBuf>) {
        for path in files.values() {
            if remove_quietly(path) {
                self.delivered.forget(path);
            } else {
                self.delivered.mark_due(path);
            }
        }
    }

    /// Deletes expired files. Run every few minutes. A file that cannot be
    /// deleted (Windows refuses while a process holds it open) stays tracked
    /// and redacted until a later sweep succeeds.
    pub fn sweep(&self) {
        self.delivered.retry_unread();
        for path in self.delivered.due(SystemTime::now()) {
            if remove_quietly(&path) {
                self.delivered.forget(&path);
            }
        }
    }
}

#[cfg(test)]
impl SecretRequests {
    /// Test hook: every delivered file is due now, as it is a day after its
    /// delivery, so the next sweep deletes it.
    pub(crate) fn expire_now_for_test(&self) {
        let now = SystemTime::now();
        for delivered in self.delivered.write().iter_mut() {
            delivered.expires_at = now;
        }
    }
}

impl Pending {
    fn shown_in(&self, thread_id: &ThreadId) -> bool {
        &self.thread_id == thread_id || self.mirror.as_ref() == Some(thread_id)
    }
}

fn still_there(outcome: &Remembered) -> bool {
    match outcome {
        Remembered::Saved(files) => files.values().all(|path| path.exists()),
        Remembered::Declined => true,
    }
}

/// Removes `path`; true when it is gone (removed now or already absent).
fn remove_quietly(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "could not delete a secret file yet; will retry");
            false
        }
    }
}

/// The answer's values, trimmed, exactly one per field.
fn checked(
    fields: &[(String, bool)],
    values: SecretValues,
) -> Result<BTreeMap<String, Zeroizing<String>>, AnswerError> {
    let values = values.0;
    if values.len() != fields.len() || !fields.iter().all(|(name, _)| values.contains_key(name)) {
        return Err(AnswerError::FieldsMismatch);
    }
    let mut checked = BTreeMap::new();
    for (name, value) in values {
        let value = Zeroizing::new(value);
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(AnswerError::Empty);
        }
        if trimmed.len() > MAX_VALUE_BYTES {
            return Err(AnswerError::TooLarge);
        }
        checked.insert(name, Zeroizing::new(trimmed.to_owned()));
    }
    Ok(checked)
}

/// What a delivered file holds, by its name.
#[derive(Debug, PartialEq, Eq)]
enum FileKind {
    /// A secret field, redacted in this thread family.
    Secret(ThreadId),
    /// A field the agent marked not secret: never redacted.
    Plain,
    /// A secret an earlier build wrote without a scope.
    Unscoped,
}

#[derive(Debug, PartialEq, Eq)]
struct FileName {
    kind: FileKind,
    partial: bool,
}

/// `<32 hex>.<hex of the scope thread id>` for a secret field and
/// `<32 hex>.plain` for a plain one.
fn file_name(id: u128, scope: Option<&ThreadId>) -> String {
    match scope {
        Some(scope) => format!("{id:032x}.{}", hex::encode(scope.as_str())),
        None => format!("{id:032x}.plain"),
    }
}

/// The file names this module writes; anything else is not ours.
fn parse_file_name(name: &str) -> Option<FileName> {
    let (name, partial) = match name.strip_suffix(".partial") {
        Some(name) => (name, true),
        None => (name, false),
    };
    let is_hex = |text: &str| {
        text.bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    };
    let (id, rest) = match name.split_once('.') {
        Some((id, rest)) => (id, Some(rest)),
        None => (name, None),
    };
    if id.len() != 32 || !is_hex(id) {
        return None;
    }
    let kind = match rest {
        None => FileKind::Unscoped,
        Some("plain") => FileKind::Plain,
        Some(scope)
            if !scope.is_empty()
                && scope.len() <= MAX_SCOPE_HEX
                && scope.len() % 2 == 0
                && is_hex(scope) =>
        {
            let bytes = hex::decode(scope).ok()?;
            FileKind::Secret(ThreadId::new(String::from_utf8(bytes).ok()?))
        }
        Some(_) => return None,
    };
    Some(FileName { kind, partial })
}

/// Where the delivered files live for `data_dir`.
///
/// On Windows the default data directory is in the roaming profile, which a
/// domain can copy to a server; the files go under the local profile instead.
pub fn files_dir(data_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let (Some(roaming), Some(local)) = (dirs::data_dir(), dirs::data_local_dir()) {
            return local_files_dir(data_dir, &roaming, &local);
        }
    }
    data_dir.join(FILES_DIR)
}

/// `data_dir`'s files folder, moved from `roaming` to `local` when the data
/// directory is inside the roaming profile.
#[cfg_attr(not(windows), allow(dead_code))]
fn local_files_dir(data_dir: &Path, roaming: &Path, local: &Path) -> PathBuf {
    match data_dir.strip_prefix(roaming) {
        Ok(relative) if roaming != local => local.join(relative).join(FILES_DIR),
        _ => data_dir.join(FILES_DIR),
    }
}

fn not_private(dir: &Path, why: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("{} {why}; rein will not keep secrets there", dir.display()),
    )
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT: a symbolic link, a junction or a mount.
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Creates the files folder, or checks the one that is there, and makes it
/// owner-only. A link or junction is refused, never followed.
pub(crate) fn open_private_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(not_private(dir, "is a link"));
            }
            if !meta.is_dir() {
                return Err(not_private(dir, "is not a folder"));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return open_private_dir(dir);
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    restrict_dir(dir)
}

/// Makes the folder owner-only through a handle that refuses links, so the
/// mode lands on this folder and nothing it might point at.
#[cfg(unix)]
fn restrict_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                not_private(dir, "is a link")
            } else {
                error
            }
        })?;
    let meta = handle.metadata()?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(not_private(dir, "belongs to another account"));
    }
    handle.set_permissions(std::fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn restrict_dir(dir: &Path) -> std::io::Result<()> {
    windows_acl::restrict(dir, true)
}

#[cfg(not(any(unix, windows)))]
fn restrict_dir(_dir: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "no owner-only folders on this platform",
    ))
}

/// The security descriptor that gives the current user, and nobody else,
/// full control, in SDDL. `P` blocks inherited entries; a folder passes the
/// same rule to what it holds (`OICI`).
#[cfg_attr(not(windows), allow(dead_code))]
fn owner_only_sddl(user_sid: &str, folder: bool) -> String {
    let inherit = if folder { "OICI" } else { "" };
    format!("D:P(A;{inherit};FA;;;{user_sid})")
}

#[cfg(windows)]
pub(crate) mod windows_acl {
    //! Owner-only access control lists, set explicitly; any failure is an
    //! error, so nothing is written under a permission rein did not set.

    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The current user's SID as a string such as `S-1-5-21-...`.
    fn current_user_sid() -> io::Result<String> {
        // SAFETY: every pointer passed is valid for the call; the token
        // handle is closed and the SID string freed on every path.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut length = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut length);
            // u64 storage keeps TOKEN_USER's pointers aligned.
            let mut buffer = vec![0u64; (length as usize).div_ceil(8).max(1)];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            );
            CloseHandle(token);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buffer.as_ptr() as *const TOKEN_USER);
            let mut string: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut string) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0;
            while *string.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(string, len));
            LocalFree(string as HLOCAL);
            Ok(sid)
        }
    }

    /// Replaces `path`'s access list with one that admits only the current
    /// user, and blocks inherited entries.
    pub(crate) fn restrict(path: &Path, folder: bool) -> io::Result<()> {
        let sddl = super::owner_only_sddl(&current_user_sid()?, folder);
        let sddl = wide(std::ffi::OsStr::new(&sddl));
        let path = wide(path.as_os_str());
        // SAFETY: the descriptor is produced by the API and freed below; the
        // DACL pointer points into it and is used only before that.
        unsafe {
            let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let result =
                if GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
                    == 0
                    || present == 0
                {
                    Err(io::Error::other("the owner-only access list was not built"))
                } else {
                    match SetNamedSecurityInfoW(
                        path.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        dacl,
                        std::ptr::null(),
                    ) {
                        0 => Ok(()),
                        code => Err(io::Error::from_raw_os_error(code as i32)),
                    }
                };
            LocalFree(descriptor as HLOCAL);
            result
        }
    }
}

/// The name a file is written under before it is complete.
fn partial_name(name: &str) -> String {
    format!("{name}.partial")
}

#[cfg(test)]
thread_local! {
    /// Runs on this thread between a secret file's write and its rename, so
    /// a test can make the rest of the write fail for real.
    static BEFORE_RENAME: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
}

/// Writes `value` to a new owner-only file called `name`.
///
/// The file is created new (never through an existing path or link), made
/// owner-only before the value goes in, filled, and only then renamed into
/// place, so a reader never sees half a value.
fn write_private_file(dir: &Path, name: &str, value: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let path = dir.join(name);
    let partial = dir.join(partial_name(name));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let result = (|| {
        let mut file = options.open(&partial)?;
        #[cfg(windows)]
        windows_acl::restrict(&partial, false)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(test)]
        if let Some(hook) = BEFORE_RENAME.with(std::cell::Cell::get) {
            hook(dir);
        }
        std::fs::rename(&partial, &path)
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(tag: &str) -> String {
        // Built at runtime, never a credential-shaped literal.
        format!("{tag}-{}", "Zq7".repeat(8))
    }

    fn field(name: &str, secret: bool) -> SecretRequestField {
        SecretRequestField {
            name: name.into(),
            label: name.into(),
            placeholder: None,
            secret,
        }
    }

    fn fields(names: &[&str]) -> Vec<SecretRequestField> {
        names.iter().map(|name| field(name, true)).collect()
    }

    fn save(pairs: &[(&str, &str)]) -> SecretAnswer {
        SecretAnswer::Save {
            values: SecretValues(
                pairs
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
            ),
        }
    }

    fn register(
        service: &SecretRequests,
        thread: &ThreadId,
        id: &str,
        fields: &[SecretRequestField],
    ) -> oneshot::Receiver<Answered> {
        service.register(thread, None, thread.clone(), id, fields)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_saved_answer_writes_owner_only_files_and_wakes_the_agent() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let mut waiting = register(&service, &thread, "sr_1", &fields(&["email", "password"]));
        let password = value("pw");
        let card = service
            .answer(
                &thread,
                "sr_1",
                save(&[("email", " someone@example.com "), ("password", &password)]),
            )
            .unwrap();
        assert_eq!(card.thread_id, thread);
        let Ok(Answered::Saved(files)) = waiting.try_recv() else {
            panic!("the agent was not woken with files");
        };
        assert_eq!(
            std::fs::read_to_string(&files["email"]).unwrap(),
            "someone@example.com"
        );
        assert_eq!(
            std::fs::read_to_string(&files["password"]).unwrap(),
            password
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&files["password"])
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
            let dir = std::fs::metadata(service.dir())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(dir & 0o777, 0o700);
        }
        // Answered once: a second answer finds nothing waiting.
        assert_eq!(
            service
                .answer(&thread, "sr_1", SecretAnswer::Decline)
                .unwrap_err(),
            AnswerError::NotWaiting
        );
        // And the value is redacted wherever its thread prints it.
        let printed = format!("token is {password}.");
        assert_eq!(
            service.delivered().redact_in(&thread, &printed),
            "token is [redacted]."
        );
    }

    /// Opus P1: only secret fields are redacted, and only in the thread
    /// family that asked; a short one-time code is redacted there too.
    #[test]
    fn only_secret_fields_are_redacted_and_only_in_their_thread() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let other = ThreadId::new("th_2");
        let _waiting = register(
            &service,
            &thread,
            "sr_1",
            &[field("email", false), field("code", true)],
        );
        let code: String = (0..6).map(|digit| char::from(b'3' + digit)).collect();
        service
            .answer(
                &thread,
                "sr_1",
                save(&[("email", "someone@example.com"), ("code", &code)]),
            )
            .unwrap();
        let delivered = service.delivered();
        let text = format!("mail someone@example.com with {code}");
        assert_eq!(
            delivered.redact_in(&thread, &text),
            "mail someone@example.com with [redacted]"
        );
        assert_eq!(delivered.redact_in(&other, &text), text);
        // A restart keeps both rules.
        drop(service);
        let service = SecretRequests::open(data.path()).unwrap();
        assert_eq!(service.delivered().count(), 2);
        assert_eq!(
            service.delivered().redact_in(&thread, &text),
            "mail someone@example.com with [redacted]"
        );
        assert_eq!(service.delivered().redact_in(&other, &text), text);
    }

    #[test]
    fn a_mirrored_card_takes_its_answer_from_the_parent_too() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let child = ThreadId::new("th_child");
        let parent = ThreadId::new("th_parent");
        let mut waiting = service.register(
            &child,
            Some(parent.clone()),
            parent.clone(),
            "sr_1",
            &fields(&["token"]),
        );
        assert!(service.is_waiting(&parent, "sr_1"));
        assert!(!service.is_waiting(&ThreadId::new("th_x"), "sr_1"));
        let card = service
            .answer(&parent, "sr_1", SecretAnswer::Decline)
            .unwrap();
        // The answer is bound to the child that asked.
        assert_eq!(card.thread_id, child);
        assert_eq!(card.mirror, Some(parent));
        assert!(matches!(waiting.try_recv(), Ok(Answered::Declined)));
    }

    #[test]
    fn answers_are_checked_before_anything_is_written() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let _waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
        let other = ThreadId::new("th_2");
        assert_eq!(
            service
                .answer(&other, "sr_1", save(&[("token", "abcd")]))
                .unwrap_err(),
            AnswerError::NotWaiting
        );
        assert_eq!(
            service
                .answer(&thread, "sr_1", save(&[("other", "abcd")]))
                .unwrap_err(),
            AnswerError::FieldsMismatch
        );
        assert_eq!(
            service
                .answer(&thread, "sr_1", save(&[("token", "  ")]))
                .unwrap_err(),
            AnswerError::Empty
        );
        let huge = "a".repeat(MAX_VALUE_BYTES + 1);
        assert_eq!(
            service
                .answer(&thread, "sr_1", save(&[("token", &huge)]))
                .unwrap_err(),
            AnswerError::TooLarge
        );
        assert_eq!(std::fs::read_dir(service.dir()).unwrap().count(), 0);
        // Still waiting after every refusal.
        assert!(service.is_waiting(&thread, "sr_1"));
    }

    #[test]
    fn an_agent_that_stopped_gets_nothing_and_leaves_no_file() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        drop(register(&service, &thread, "sr_1", &fields(&["token"])));
        let secret = value("gone");
        assert_eq!(
            service
                .answer(&thread, "sr_1", save(&[("token", &secret)]))
                .unwrap_err(),
            AnswerError::AgentStopped
        );
        assert_eq!(std::fs::read_dir(service.dir()).unwrap().count(), 0);
        assert!(service.delivered().is_empty());
    }

    #[test]
    fn a_withdrawn_card_refuses_its_answer() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let _waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
        assert!(service.withdraw("sr_1"));
        assert!(!service.withdraw("sr_1"));
        assert_eq!(
            service
                .answer(&thread, "sr_1", SecretAnswer::Decline)
                .unwrap_err(),
            AnswerError::NotWaiting
        );
    }

    /// GPT P0: a restart deletes only the files this module writes. A stray
    /// file someone put there is left alone.
    #[test]
    fn a_restart_keeps_redacting_live_files_and_cleans_only_its_own() {
        let data = tempfile::tempdir().unwrap();
        let secret = value("kept");
        let thread = ThreadId::new("th_1");
        {
            let service = SecretRequests::open(data.path()).unwrap();
            let _waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
            service
                .answer(&thread, "sr_1", save(&[("token", &secret)]))
                .unwrap();
        }
        let dir = files_dir(data.path());
        let partial = format!("{}.partial", file_name(7, Some(&thread)));
        std::fs::write(dir.join(&partial), "x").unwrap();
        std::fs::write(dir.join("notes.txt"), "keep me").unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        assert_eq!(service.delivered().count(), 1);
        assert_eq!(
            service
                .delivered()
                .redact_in(&thread, &format!("echo {secret}")),
            "echo [redacted]"
        );
        let names = names(&dir);
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"notes.txt".to_owned()), "{names:?}");
        assert!(!names.contains(&partial), "{names:?}");
    }

    /// GPT P0: a folder that is a link is refused, and nothing it points at
    /// is changed or deleted.
    #[cfg(unix)]
    #[test]
    fn a_linked_files_folder_is_refused_and_its_target_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let stray = elsewhere
            .path()
            .join(file_name(1, Some(&ThreadId::new("th_1"))));
        std::fs::write(&stray, "someone else's").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data.path().join(FILES_DIR)).unwrap();
        let error = match SecretRequests::open(data.path()) {
            Ok(_) => panic!("a linked folder was used"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(stray.exists(), "a file behind the link was deleted");
        let mode = std::fs::metadata(elsewhere.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "the link's target was changed");
    }

    /// A link inside the folder is not followed or deleted.
    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_folder_is_left_alone() {
        let data = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        std::fs::write(&target, "outside").unwrap();
        let dir = files_dir(data.path());
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join(format!("{}.partial", file_name(3, None)));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        assert_eq!(service.delivered().count(), 0);
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside");
    }

    #[test]
    fn expired_values_stay_redacted_until_their_file_is_gone() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let path =
            write_private_file(service.dir(), &file_name(1, Some(&thread)), "old-value").unwrap();
        service.delivered.add(Delivered {
            value: Some(Zeroizing::new("old-value".into())),
            scope: Some(thread.clone()),
            path: path.clone(),
            expires_at: SystemTime::now() - Duration::from_secs(1),
            unread: false,
        });
        // Due, but still on disk: still redacted.
        assert_eq!(
            service.delivered().redact_in(&thread, "old-value"),
            "[redacted]"
        );
        service.sweep();
        assert!(!path.exists());
        assert_eq!(service.delivered().count(), 0);
        assert_eq!(
            service.delivered().redact_in(&thread, "old-value"),
            "old-value"
        );
    }

    /// GPT P1: a deletion that fails keeps the value tracked and redacted,
    /// and a later sweep retries it.
    #[cfg(unix)]
    #[test]
    fn a_failed_deletion_is_retried_and_stays_redacted() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let path =
            write_private_file(service.dir(), &file_name(1, Some(&thread)), "stuck-value").unwrap();
        service.delivered.add(Delivered {
            value: Some(Zeroizing::new("stuck-value".into())),
            scope: Some(thread.clone()),
            path: path.clone(),
            expires_at: SystemTime::now() - Duration::from_secs(1),
            unread: false,
        });
        // A folder nobody may write to refuses the deletion, as Windows
        // does while a process holds the file open.
        std::fs::set_permissions(service.dir(), std::fs::Permissions::from_mode(0o500)).unwrap();
        service.sweep();
        let refused = path.exists();
        std::fs::set_permissions(service.dir(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if refused {
            assert_eq!(service.delivered().count(), 1);
            assert_eq!(
                service.delivered().redact_in(&thread, "stuck-value"),
                "[redacted]"
            );
        }
        service.sweep();
        assert!(!path.exists());
        assert_eq!(service.delivered().count(), 0);
    }

    /// A service on `data`'s folder as a restart finds it, without the
    /// open that makes the folder owner-only again.
    #[cfg(unix)]
    fn restarted(data: &Path) -> Arc<SecretRequests> {
        let service = Arc::new(SecretRequests {
            dir: files_dir(data),
            unavailable: None,
            delivered: Arc::new(DeliveredValues::default()),
            pending: Mutex::new(HashMap::new()),
            keys: Arc::new(Mutex::new(HashMap::new())),
        });
        service.load();
        service
    }

    #[cfg(unix)]
    fn is_root() -> bool {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    /// GPT P1: a live secret file a restart can neither read nor delete (as
    /// Windows refuses while a process holds it) stays tracked. Sweeps read
    /// it again, so its value is redacted once it can be, and delete it once
    /// they can.
    #[cfg(unix)]
    #[test]
    fn a_locked_file_at_restart_stays_pending_and_is_retried() {
        use std::os::unix::fs::PermissionsExt;
        if is_root() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let thread = ThreadId::new("th_1");
        let secret = value("locked");
        let path = {
            let service = SecretRequests::open(data.path()).unwrap();
            let mut waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
            service
                .answer(&thread, "sr_1", save(&[("token", &secret)]))
                .unwrap();
            let Ok(Answered::Saved(files)) = waiting.try_recv() else {
                panic!("not saved");
            };
            files["token"].clone()
        };
        let dir = files_dir(data.path());
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(&path, 0o000);
        mode(&dir, 0o500);
        let service = restarted(data.path());
        assert!(path.exists());
        assert_eq!(
            service.delivered().count(),
            1,
            "the locked file was dropped"
        );
        // Readable again, but still not deletable: the next sweep reads it,
        // so its value is redacted from then on.
        mode(&path, 0o600);
        service.sweep();
        assert!(path.exists());
        assert_eq!(
            service
                .delivered()
                .redact_in(&thread, &format!("echo {secret}")),
            "echo [redacted]"
        );
        // Deletable again: the next sweep removes it.
        mode(&dir, 0o700);
        service.sweep();
        assert!(!path.exists());
        assert_eq!(service.delivered().count(), 0);
    }

    /// GPT P1: a partial file a restart cannot delete stays tracked until a
    /// sweep can.
    #[cfg(unix)]
    #[test]
    fn an_undeletable_partial_file_is_retried() {
        use std::os::unix::fs::PermissionsExt;
        if is_root() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        drop(SecretRequests::open(data.path()).unwrap());
        let dir = files_dir(data.path());
        let thread = ThreadId::new("th_1");
        let partial = dir.join(partial_name(&file_name(9, Some(&thread))));
        std::fs::write(&partial, "half-a-value").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let service = restarted(data.path());
        assert_eq!(service.delivered().count(), 1);
        assert_eq!(
            service.delivered().redact_in(&thread, "half-a-value"),
            "[redacted]"
        );
        service.sweep();
        assert!(partial.exists());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        service.sweep();
        assert!(!partial.exists());
        assert_eq!(service.delivered().count(), 0);
    }

    /// GPT P2 r3: a write that fails half way, whose partial file cannot be
    /// deleted either, leaves that partial tracked and redacted by the same
    /// running service, which deletes it once it can. The folder turns
    /// read-only between the write and the rename, so both really fail.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_whose_partial_cannot_be_deleted_is_retried() {
        use std::os::unix::fs::PermissionsExt;
        if is_root() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let dir = files_dir(data.path());
        let thread = ThreadId::new("th_1");
        let _waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
        let secret = value("partial");
        fn lock(dir: &Path) {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        BEFORE_RENAME.with(|hook| hook.set(Some(lock)));
        let answered = service.answer(&thread, "sr_1", save(&[("token", &secret)]));
        BEFORE_RENAME.with(|hook| hook.set(None));
        assert_eq!(answered.unwrap_err(), AnswerError::Storage);
        let partials: Vec<String> = names(&dir)
            .into_iter()
            .filter(|name| name.ends_with(".partial"))
            .collect();
        assert_eq!(partials.len(), 1, "the failed write left no partial");
        assert_eq!(service.delivered().count(), 1, "the partial was forgotten");
        assert_eq!(
            service
                .delivered()
                .redact_in(&thread, &format!("echo {secret}")),
            "echo [redacted]"
        );
        // Still locked: the sweep keeps it. Unlocked: the sweep deletes it.
        service.sweep();
        assert_eq!(service.delivered().count(), 1);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        service.sweep();
        assert!(names(&dir).iter().all(|name| !name.ends_with(".partial")));
        assert_eq!(service.delivered().count(), 0);
    }

    /// Opus P2: a folder that cannot be opened safely turns secret cards
    /// off, says why, and refuses answers; it does not stop the daemon.
    #[cfg(unix)]
    #[test]
    fn an_unsafe_folder_turns_secrets_off_instead_of_failing() {
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data.path().join(FILES_DIR)).unwrap();
        let service = SecretRequests::open_or_unavailable(data.path());
        let why = service.unavailable().expect("off");
        assert!(why.contains("is a link"), "{why}");
        let thread = ThreadId::new("th_1");
        let _waiting = register(&service, &thread, "sr_1", &fields(&["token"]));
        assert_eq!(
            service
                .answer(&thread, "sr_1", save(&[("token", "abcd")]))
                .unwrap_err(),
            AnswerError::FolderUnavailable
        );
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        // A folder that opens is on.
        let fine = tempfile::tempdir().unwrap();
        assert!(
            SecretRequests::open_or_unavailable(fine.path())
                .unavailable()
                .is_none()
        );
    }

    #[test]
    fn short_values_and_overlaps_redact_sensibly() {
        let delivered = DeliveredValues::default();
        let far = SystemTime::now() + FILE_TTL;
        let scope = ThreadId::new("th_1");
        for (index, text) in ["abc", "token", "token-long"].into_iter().enumerate() {
            delivered.add(Delivered {
                value: Some(Zeroizing::new(text.into())),
                scope: Some(scope.clone()),
                path: PathBuf::from(index.to_string()),
                expires_at: far,
                unread: false,
            });
        }
        assert_eq!(
            delivered.redact_in(&scope, "abc token token-long"),
            "abc [redacted] [redacted]"
        );
        assert_eq!(
            delivered.redact("abc token token-long"),
            "abc [redacted] [redacted]"
        );
    }

    /// GPT P1: a retry key belongs to the turn that used it. Two calls in
    /// one turn share one card; a later turn (or harness) asks again.
    #[test]
    fn retry_keys_are_reserved_per_turn() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("tu_1");
        let Reserved::Fresh(ticket) = service.reserve(&thread, &turn, "key") else {
            panic!("the first call did not get the key");
        };
        // An overlapping call joins the waiting one instead of a new card.
        let Reserved::Joined(mut joined) = service.reserve(&thread, &turn, "key") else {
            panic!("an overlapping call opened a second card");
        };
        let path = write_private_file(service.dir(), &file_name(1, Some(&thread)), "v").unwrap();
        ticket.finish(Shared::Saved(BTreeMap::from([(
            "value".into(),
            path.clone(),
        )])));
        assert!(matches!(
            &*joined.borrow_and_update(),
            Some(Shared::Saved(_))
        ));
        // A retry in the same turn gets the same files ...
        assert!(matches!(
            service.reserve(&thread, &turn, "key"),
            Reserved::Recalled(Remembered::Saved(_))
        ));
        // ... a later turn, or another thread, opens a new card.
        assert!(matches!(
            service.reserve(&thread, &TurnId::new("tu_2"), "key"),
            Reserved::Fresh(_)
        ));
        assert!(matches!(
            service.reserve(&ThreadId::new("th_2"), &turn, "key"),
            Reserved::Fresh(_)
        ));
    }

    #[test]
    fn a_dropped_call_frees_its_key_and_ends_joined_calls() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("tu_1");
        let Reserved::Fresh(ticket) = service.reserve(&thread, &turn, "key") else {
            panic!("no key");
        };
        let Reserved::Joined(joined) = service.reserve(&thread, &turn, "key") else {
            panic!("not joined");
        };
        drop(ticket);
        assert!(
            joined.has_changed().is_err(),
            "the joined call kept waiting"
        );
        assert!(matches!(
            service.reserve(&thread, &turn, "key"),
            Reserved::Fresh(_)
        ));
    }

    #[test]
    fn file_names_round_trip_and_strangers_are_not_ours() {
        let thread = ThreadId::new("th_01J/odd id");
        let name = file_name(42, Some(&thread));
        assert_eq!(
            parse_file_name(&name),
            Some(FileName {
                kind: FileKind::Secret(thread),
                partial: false
            })
        );
        assert_eq!(
            parse_file_name(&format!("{}.partial", file_name(1, None))),
            Some(FileName {
                kind: FileKind::Plain,
                partial: true
            })
        );
        assert_eq!(
            parse_file_name(&format!("{:032x}", 5u128)).map(|name| name.kind),
            Some(FileKind::Unscoped)
        );
        for stranger in [
            "notes.txt",
            "0123",
            ".partial",
            "0123456789abcdef0123456789ABCDEF",
        ] {
            assert_eq!(parse_file_name(stranger), None, "{stranger}");
        }
        assert_eq!(
            parse_file_name(&format!("{:032x}.zz", 5u128)),
            None,
            "a scope that is not hex"
        );
    }

    /// GPT P0 + Opus P2: on Windows the files leave the roaming profile.
    #[test]
    fn a_roaming_data_dir_keeps_its_files_in_the_local_profile() {
        let roaming = Path::new("/profile/AppData/Roaming");
        let local = Path::new("/profile/AppData/Local");
        assert_eq!(
            local_files_dir(&roaming.join("rein"), roaming, local),
            local.join("rein").join(FILES_DIR)
        );
        // A data directory somewhere else keeps its own folder.
        assert_eq!(
            local_files_dir(Path::new("/srv/rein"), roaming, local),
            Path::new("/srv/rein").join(FILES_DIR)
        );
    }

    /// The Windows access list admits the current user only and blocks
    /// inherited entries; a folder passes it on to its files.
    #[test]
    fn the_owner_only_access_list_names_only_the_user() {
        let sid = "S-1-5-21-1-2-3-1001";
        assert_eq!(
            owner_only_sddl(sid, true),
            "D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)"
        );
        assert_eq!(
            owner_only_sddl(sid, false),
            "D:P(A;;FA;;;S-1-5-21-1-2-3-1001)"
        );
    }
}
