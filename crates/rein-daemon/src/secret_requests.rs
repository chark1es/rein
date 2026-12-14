//! Private secret cards (ADR-151).
//!
//! An agent rein runs calls `request_secret`; the thread shows a card; the
//! person types the values on any of their devices. The values travel inside
//! the end-to-end encrypted client connection to this daemon, are written to
//! owner-only files, and the agent is told the paths. Nothing else holds them:
//! the journal records the card's label and outcome only, the protocol never
//! sends a value back out, and no log line names one.
//!
//! A delivered value is also kept in memory for as long as its file lives, so
//! the transcript can redact it if a command or the agent prints it
//! ([`DeliveredValues::redact`]). Files last a day; a sweep deletes them, and
//! a daemon restart reads the live ones back so redaction survives it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use rein_protocol::{
    ProtoError, ProtoErrorCode, SecretAnswer, SecretRequestField, SecretValues, ThreadId,
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

/// How long a delivered file (and its redaction) lives.
pub const FILE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The directory, inside the data directory, that holds delivered files.
pub const FILES_DIR: &str = "secret-files";

/// Values shorter than this are not redacted: a three-character value would
/// blank out ordinary words across every transcript for a day.
pub const MIN_REDACTED_LEN: usize = 4;

/// The largest single value a card takes.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

/// How long the outcome of a call with a `client_request_id` is remembered,
/// so a retried call gets the same files instead of a second card.
const RETRY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// What the waiting tool call hears.
#[derive(Debug)]
pub enum Answered {
    /// The values were written; one file per field name.
    Saved(BTreeMap<String, PathBuf>),
    /// The person declined.
    Declined,
}

/// The outcome a retried call is given again.
#[derive(Clone, Debug)]
pub enum Remembered {
    /// The files the first call returned.
    Saved(BTreeMap<String, PathBuf>),
    /// The person declined.
    Declined,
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
        };
        ProtoError::new(code, error.to_string(), hint)
    }
}

struct Delivered {
    value: Zeroizing<String>,
    path: PathBuf,
    expires_at: SystemTime,
}

/// Values handed to agents in the last day, for redaction.
#[derive(Default)]
pub struct DeliveredValues {
    values: RwLock<Vec<Delivered>>,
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

    /// `text` with every live delivered value replaced by `[redacted]`.
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let values = self.read();
        if values.is_empty() {
            return Cow::Borrowed(text);
        }
        let now = SystemTime::now();
        let mut output = Cow::Borrowed(text);
        // Longest first, so a value that contains another is removed whole.
        let mut live: Vec<&str> = values
            .iter()
            .filter(|delivered| delivered.expires_at > now)
            .map(|delivered| delivered.value.as_str())
            .filter(|value| value.len() >= MIN_REDACTED_LEN)
            .collect();
        live.sort_by_key(|value| std::cmp::Reverse(value.len()));
        for value in live {
            if output.contains(value) {
                output = Cow::Owned(output.replace(value, "[redacted]"));
            }
        }
        output
    }

    /// Whether nothing is being redacted.
    pub fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// How many delivered values (one per file) are live.
    pub fn count(&self) -> usize {
        let now = SystemTime::now();
        self.read()
            .iter()
            .filter(|delivered| delivered.expires_at > now)
            .count()
    }

    fn add(&self, value: Zeroizing<String>, path: PathBuf, expires_at: SystemTime) {
        self.write().push(Delivered {
            value,
            path,
            expires_at,
        });
    }

    /// Drops expired values and returns their paths.
    fn expire(&self, now: SystemTime) -> Vec<PathBuf> {
        let mut values = self.write();
        let mut expired = Vec::new();
        values.retain(|delivered| {
            if delivered.expires_at > now {
                true
            } else {
                expired.push(delivered.path.clone());
                false
            }
        });
        expired
    }

    fn forget_paths(&self, paths: &[PathBuf]) {
        self.write()
            .retain(|delivered| !paths.contains(&delivered.path));
    }
}

struct Pending {
    thread_id: ThreadId,
    fields: Vec<String>,
    answer: oneshot::Sender<Answered>,
}

/// The daemon's secret cards and delivered files.
pub struct SecretRequests {
    dir: PathBuf,
    delivered: Arc<DeliveredValues>,
    pending: Mutex<HashMap<String, Pending>>,
    remembered: Mutex<HashMap<(ThreadId, String), (Instant, Remembered)>>,
}

impl SecretRequests {
    /// Opens `<data_dir>/secret-files`, deletes what expired and reads the
    /// live values back for redaction.
    pub fn open(data_dir: &Path) -> std::io::Result<Arc<Self>> {
        let dir = data_dir.join(FILES_DIR);
        create_private_dir(&dir)?;
        let service = Arc::new(Self {
            dir,
            delivered: Arc::new(DeliveredValues::default()),
            pending: Mutex::new(HashMap::new()),
            remembered: Mutex::new(HashMap::new()),
        });
        service.load();
        Ok(service)
    }

    fn load(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
            let expires_at = modified.map(|modified| modified + FILE_TTL);
            let live = expires_at.is_some_and(|expires_at| expires_at > now);
            if !is_file_name(&name) || !live {
                // A partial write, a stray file or an expired value.
                let _ = std::fs::remove_file(&path);
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(value) => {
                    if let Some(expires_at) = expires_at {
                        self.delivered.add(Zeroizing::new(value), path, expires_at);
                    }
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                }
            }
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
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remembered(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<(ThreadId, String), (Instant, Remembered)>> {
        self.remembered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts waiting for an answer to `request_id`.
    pub fn register(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
        fields: &[SecretRequestField],
    ) -> oneshot::Receiver<Answered> {
        let (answer, receiver) = oneshot::channel();
        self.pending().insert(
            request_id.to_owned(),
            Pending {
                thread_id: thread_id.clone(),
                fields: fields.iter().map(|field| field.name.clone()).collect(),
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

    /// Whether `request_id` is waiting in `thread_id`.
    pub fn is_waiting(&self, thread_id: &ThreadId, request_id: &str) -> bool {
        self.pending()
            .get(request_id)
            .is_some_and(|pending| &pending.thread_id == thread_id)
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
    ) -> Result<Answered, AnswerError> {
        let values = match answer {
            SecretAnswer::Decline => None,
            SecretAnswer::Save { values } => Some(values),
        };
        // Check against the waiting card without taking it yet.
        let fields = {
            let pending = self.pending();
            let card = pending
                .get(request_id)
                .filter(|card| &card.thread_id == thread_id)
                .ok_or(AnswerError::NotWaiting)?;
            card.fields.clone()
        };
        let values = values.map(|values| checked(&fields, values)).transpose()?;
        let written = values.map(|values| self.write_files(&values)).transpose()?;
        let Some(card) = self
            .pending()
            .remove(request_id)
            .filter(|card| &card.thread_id == thread_id)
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
        Ok(echo)
    }

    fn write_files(
        &self,
        values: &BTreeMap<String, Zeroizing<String>>,
    ) -> Result<BTreeMap<String, PathBuf>, AnswerError> {
        create_private_dir(&self.dir).map_err(|_| AnswerError::Storage)?;
        let mut written = BTreeMap::new();
        for (name, value) in values {
            match write_private_file(&self.dir, value) {
                Ok(path) => {
                    self.delivered
                        .add(value.clone(), path.clone(), SystemTime::now() + FILE_TTL);
                    written.insert(name.clone(), path);
                }
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "could not write a secret file");
                    self.discard(&written);
                    return Err(AnswerError::Storage);
                }
            }
        }
        Ok(written)
    }

    fn discard(&self, files: &BTreeMap<String, PathBuf>) {
        let paths: Vec<PathBuf> = files.values().cloned().collect();
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }
        self.delivered.forget_paths(&paths);
    }

    /// The outcome an earlier call with this retry key got, while its files
    /// still exist.
    pub fn recall(&self, thread_id: &ThreadId, key: &str) -> Option<Remembered> {
        let mut remembered = self.remembered();
        remembered.retain(|_, (at, _)| at.elapsed() < RETRY_TTL);
        let (_, outcome) = remembered.get(&(thread_id.clone(), key.to_owned()))?;
        match outcome {
            Remembered::Saved(files) if !files.values().all(|path| path.exists()) => None,
            outcome => Some(outcome.clone()),
        }
    }

    /// Remembers what a call with this retry key got.
    pub fn remember(&self, thread_id: &ThreadId, key: &str, outcome: Remembered) {
        self.remembered().insert(
            (thread_id.clone(), key.to_owned()),
            (Instant::now(), outcome),
        );
    }

    /// Deletes expired files. Run every few minutes.
    pub fn sweep(&self) {
        for path in self.delivered.expire(SystemTime::now()) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The answer's values, trimmed, exactly one per field.
fn checked(
    fields: &[String],
    values: SecretValues,
) -> Result<BTreeMap<String, Zeroizing<String>>, AnswerError> {
    let values = values.0;
    if values.len() != fields.len() || !fields.iter().all(|name| values.contains_key(name)) {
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

fn is_file_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes `value` to a new owner-only file under a random name.
///
/// The file is created new (never through an existing path or link), filled,
/// and only then renamed into place, so a reader never sees half a value.
fn write_private_file(dir: &Path, value: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let name = format!("{:032x}", rand::random::<u128>());
    let path = dir.join(&name);
    let partial = dir.join(format!("{name}.partial"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&partial)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        drop(file);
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

    fn fields(names: &[&str]) -> Vec<SecretRequestField> {
        names
            .iter()
            .map(|name| SecretRequestField {
                name: (*name).into(),
                label: (*name).into(),
                placeholder: None,
                secret: true,
            })
            .collect()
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

    #[test]
    fn a_saved_answer_writes_owner_only_files_and_wakes_the_agent() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let mut waiting = service.register(&thread, "sr_1", &fields(&["email", "password"]));
        let password = value("pw");
        service
            .answer(
                &thread,
                "sr_1",
                save(&[("email", " someone@example.com "), ("password", &password)]),
            )
            .unwrap();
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
        // And the value is redacted wherever it is printed.
        let printed = format!("token is {password}.");
        assert_eq!(service.delivered().redact(&printed), "token is [redacted].");
    }

    #[test]
    fn answers_are_checked_before_anything_is_written() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let _waiting = service.register(&thread, "sr_1", &fields(&["token"]));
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
        drop(service.register(&thread, "sr_1", &fields(&["token"])));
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
        let _waiting = service.register(&thread, "sr_1", &fields(&["token"]));
        assert!(service.withdraw("sr_1"));
        assert!(!service.withdraw("sr_1"));
        assert_eq!(
            service
                .answer(&thread, "sr_1", SecretAnswer::Decline)
                .unwrap_err(),
            AnswerError::NotWaiting
        );
    }

    #[test]
    fn a_restart_keeps_redacting_live_files_and_deletes_the_rest() {
        let data = tempfile::tempdir().unwrap();
        let secret = value("kept");
        {
            let service = SecretRequests::open(data.path()).unwrap();
            let thread = ThreadId::new("th_1");
            let _waiting = service.register(&thread, "sr_1", &fields(&["token"]));
            service
                .answer(&thread, "sr_1", save(&[("token", &secret)]))
                .unwrap();
        }
        let dir = data.path().join(FILES_DIR);
        std::fs::write(dir.join("0123456789abcdef0123456789abcdef.partial"), "x").unwrap();
        std::fs::write(dir.join("stray"), "x").unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        assert_eq!(service.delivered().count(), 1);
        assert_eq!(
            service.delivered().redact(&format!("echo {secret}")),
            "echo [redacted]"
        );
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(is_file_name(&names[0]));
    }

    #[test]
    fn expired_values_are_deleted_and_no_longer_redacted() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let path = write_private_file(service.dir(), "old-value").unwrap();
        service.delivered.add(
            Zeroizing::new("old-value".into()),
            path.clone(),
            SystemTime::now() - Duration::from_secs(1),
        );
        assert_eq!(service.delivered().redact("old-value"), "old-value");
        service.sweep();
        assert!(!path.exists());
        assert_eq!(service.delivered().count(), 0);
    }

    #[test]
    fn short_values_and_overlaps_redact_sensibly() {
        let delivered = DeliveredValues::default();
        let far = SystemTime::now() + FILE_TTL;
        delivered.add(Zeroizing::new("abc".into()), PathBuf::from("a"), far);
        delivered.add(Zeroizing::new("token".into()), PathBuf::from("b"), far);
        delivered.add(Zeroizing::new("token-long".into()), PathBuf::from("c"), far);
        assert_eq!(
            delivered.redact("abc token token-long"),
            "abc [redacted] [redacted]"
        );
    }

    #[test]
    fn retry_keys_return_the_same_outcome_while_files_exist() {
        let data = tempfile::tempdir().unwrap();
        let service = SecretRequests::open(data.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let path = write_private_file(service.dir(), "v").unwrap();
        service.remember(
            &thread,
            "key",
            Remembered::Saved(BTreeMap::from([("value".into(), path.clone())])),
        );
        assert!(matches!(
            service.recall(&thread, "key"),
            Some(Remembered::Saved(_))
        ));
        assert!(service.recall(&ThreadId::new("th_2"), "key").is_none());
        std::fs::remove_file(path).unwrap();
        assert!(service.recall(&thread, "key").is_none());
    }
}
