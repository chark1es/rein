//! Secret references: `op://vault/item/field` read through the 1Password CLI
//! (ADR-151).
//!
//! A value that starts with `op://` in an MCP server's environment or headers,
//! or in an ACP agent's environment, is stored as that reference. The daemon
//! reads it with `op read` only when the process that needs it starts, and the
//! value lives in memory only: it is handed to the child and kept in a short
//! cache, never written to `mcp.db`, the journal, a log or the protocol.
//!
//! `op` runs with the daemon's own environment, so it honours what 1Password
//! documents: the desktop app integration or `op signin`, a service account
//! (`OP_SERVICE_ACCOUNT_TOKEN`) or a Connect server (`OP_CONNECT_HOST` with
//! `OP_CONNECT_TOKEN`), and `OP_ACCOUNT` to pick an account. It runs with
//! `--cache=false`, as T3 Code does: the `op` daemon can hang on prompts a
//! background service cannot show.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rein_protocol::{OnePasswordMode, OnePasswordStatus, SecretReferenceCheck};
use zeroize::Zeroizing;

/// What every reference starts with.
pub const OP_SCHEME: &str = "op://";

/// The longest reference accepted, as in T3 Code.
const MAX_REFERENCE_LENGTH: usize = 1024;

/// How long one read may take: long enough to reach a fingerprint reader,
/// short enough not to wedge a server start.
pub const READ_TIMEOUT: Duration = Duration::from_secs(45);

/// How long the status probe waits for `op`.
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a value read once is reused, so a server that restarts does not
/// ask the 1Password app again each time.
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// How long a failed read, a timeout included, is remembered. A server that
/// cannot start retries with backoff, and each new `op read` could raise
/// another 1Password prompt; opening Settings → Secrets or checking a
/// reference clears it at once.
const FAILURE_TTL: Duration = Duration::from_secs(2 * 60);

/// The longest a one-off check of a reference takes in all, waiting for an
/// earlier read included. A client waits this long plus a little for transit.
pub const CHECK_DEADLINE: Duration = READ_TIMEOUT;

/// Values shorter than this are not redacted from a process's output.
///
/// Held values are scrubbed from every thread while the process runs, not
/// only its own, and an `op://` reference can name a plain field too (a
/// user name such as `postgres`): a short value would blank ordinary words
/// everywhere. Eight characters keeps that to values no prose repeats.
pub const MIN_LIVE_LEN: usize = 8;

/// Values read from 1Password that a running process holds (ADR-151).
///
/// Each MCP server or ACP agent started with `op://` values registers them
/// for as long as the process lives, and everything rein shows or logs from
/// that process (its diagnostics, RPC results, errors and transcript) is
/// scrubbed of them. The daemon's transcript redactor reads the same set.
#[derive(Default)]
pub struct LiveValues {
    held: Mutex<HashMap<u64, Vec<Zeroizing<String>>>>,
    next: std::sync::atomic::AtomicU64,
    /// When a set of values last stopped being held.
    released: Mutex<Option<std::time::SystemTime>>,
}

/// The process-wide set of held 1Password values.
pub fn live_values() -> &'static LiveValues {
    static LIVE: OnceLock<LiveValues> = OnceLock::new();
    LIVE.get_or_init(LiveValues::default)
}

/// Keeps a set of values registered while any clone of it lives.
#[derive(Clone)]
pub struct LiveGuard {
    _slot: Arc<GuardSlot>,
}

struct GuardSlot {
    owner: &'static LiveValues,
    id: u64,
}

impl Drop for GuardSlot {
    fn drop(&mut self) {
        if self.owner.held().remove(&self.id).is_some() {
            *self
                .owner
                .released
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(std::time::SystemTime::now());
        }
    }
}

impl LiveGuard {
    /// The values this guard holds, longest first.
    pub fn values(&self) -> Vec<Zeroizing<String>> {
        let mut values = self
            ._slot
            .owner
            .held()
            .get(&self._slot.id)
            .cloned()
            .unwrap_or_default();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values
    }
}

impl std::fmt::Debug for LiveGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LiveGuard(..)")
    }
}

impl LiveValues {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Vec<Zeroizing<String>>>> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers `values` until the returned guard (and every clone) drops.
    pub fn hold(&'static self, values: Vec<Zeroizing<String>>) -> Option<LiveGuard> {
        let values: Vec<Zeroizing<String>> = values
            .into_iter()
            .filter(|value| value.len() >= MIN_LIVE_LEN)
            .collect();
        if values.is_empty() {
            return None;
        }
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.held().insert(id, values);
        Some(LiveGuard {
            _slot: Arc::new(GuardSlot { owner: self, id }),
        })
    }

    /// Holds again whichever of `values` are registered now, so a task that
    /// outlives its caller (a stderr reader) keeps them scrubbed.
    pub fn hold_present<'a>(
        &'static self,
        values: impl IntoIterator<Item = &'a String>,
    ) -> Option<LiveGuard> {
        let live = self.snapshot();
        if live.is_empty() {
            return None;
        }
        let present = values
            .into_iter()
            .filter(|value| live.iter().any(|held| held.as_str() == value.as_str()))
            .map(|value| Zeroizing::new(value.clone()))
            .collect();
        self.hold(present)
    }

    /// Whether no value is held.
    pub fn is_empty(&self) -> bool {
        self.held().is_empty()
    }

    /// When a set of values last stopped being held (its process ended), if
    /// one ever did. Text written before then may hold a value that is no
    /// longer masked, so a copy of it made now is not known to be clean.
    pub fn last_release(&self) -> Option<std::time::SystemTime> {
        *self
            .released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Every held value, longest first.
    pub fn snapshot(&self) -> Vec<Zeroizing<String>> {
        let held = self.held();
        let mut values: Vec<Zeroizing<String>> = held.values().flatten().cloned().collect();
        drop(held);
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup_by(|a, b| a.as_str() == b.as_str());
        values
    }

    /// `text` with every held value replaced by `[redacted]`.
    pub fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.is_empty() {
            return std::borrow::Cow::Borrowed(text);
        }
        redact_values(&self.snapshot(), text)
    }

    /// Applies [`LiveValues::redact`] to every string inside `value`.
    pub fn redact_json(&self, value: &mut serde_json::Value) {
        if self.is_empty() {
            return;
        }
        let values = self.snapshot();
        walk_json(value, &|text: &mut String| {
            if let std::borrow::Cow::Owned(redacted) = redact_values(&values, text) {
                *text = redacted;
            }
        });
    }
}

/// `text` with each of `values` (longest first) replaced by `[redacted]`.
pub fn redact_values<'a, S: AsRef<str>>(values: &[S], text: &'a str) -> std::borrow::Cow<'a, str> {
    let mut output = std::borrow::Cow::Borrowed(text);
    for value in values {
        let value = value.as_ref();
        if !value.is_empty() && output.contains(value) {
            output = std::borrow::Cow::Owned(output.replace(value, "[redacted]"));
        }
    }
    output
}

pub(crate) fn walk_json(value: &mut serde_json::Value, text: &impl Fn(&mut String)) {
    match value {
        serde_json::Value::String(string) => text(string),
        serde_json::Value::Array(items) => items.iter_mut().for_each(|item| walk_json(item, text)),
        serde_json::Value::Object(map) => map.values_mut().for_each(|item| walk_json(item, text)),
        _ => {}
    }
}

/// Values resolved for one process start, and the guard that keeps them
/// scrubbed from what that process prints while it runs.
pub struct Resolved {
    /// Every value, `op://` ones read.
    pub values: BTreeMap<String, String>,
    /// Held while the process lives; `None` when nothing was read.
    pub guard: Option<LiveGuard>,
}

/// Whether `value` is meant as a reference (it may still be malformed).
pub fn is_reference(value: &str) -> bool {
    value.trim_start().starts_with(OP_SCHEME)
}

/// A checked `op://vault/item/[section/]field[?attribute=value]` reference.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OpReference(String);

impl OpReference {
    /// Parses a reference with 1Password's own grammar.
    ///
    /// Names hold letters, digits, `.`, `_`, `-` and inner spaces; anything
    /// else must be written as the item's id. The whole value starts with
    /// `op://`, so as one `op` argument it can never read as a flag.
    pub fn parse(value: &str) -> Result<Self, ReferenceError> {
        let invalid = || ReferenceError::new(ReferenceErrorKind::Invalid, value);
        let value = value.trim();
        if value.len() > MAX_REFERENCE_LENGTH {
            return Err(invalid());
        }
        let rest = value.strip_prefix(OP_SCHEME).ok_or_else(invalid)?;
        let (path, query) = match rest.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (rest, None),
        };
        let segments: Vec<&str> = path.split('/').collect();
        if !(3..=4).contains(&segments.len()) || !segments.iter().all(|name| valid_name(name)) {
            return Err(invalid());
        }
        if let Some(query) = query {
            let (key, attribute) = query.split_once('=').ok_or_else(invalid)?;
            let key_ok = !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '-');
            let attribute_ok = !attribute.is_empty()
                && attribute
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !key_ok || !attribute_ok {
                return Err(invalid());
            }
        }
        Ok(Self(value.to_owned()))
    }

    /// The reference as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn valid_name(name: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut chars = name.chars();
    let (Some(first), Some(last)) = (chars.next(), name.chars().last()) else {
        return false;
    };
    allowed(first) && allowed(last) && name.chars().all(|c| allowed(c) || c == ' ')
}

/// Why a reference could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceErrorKind {
    /// Not `op://vault/item/field`.
    Invalid,
    /// No `op` executable on the daemon's `PATH`.
    NotInstalled,
    /// `op` is not signed in, or its token was refused.
    NotSignedIn,
    /// The 1Password app did not approve the read.
    Denied,
    /// The vault, item or field does not exist for this account.
    NotFound,
    /// The Connect server did not answer.
    Unreachable,
    /// Both a service account and Connect are configured.
    Conflict,
    /// `op` did not answer in time.
    Timeout,
    /// The field exists and is empty.
    Empty,
    /// Anything else `op` reported; only its exit code is kept.
    Failed(Option<i32>),
}

/// A failed read. It names the reference (a path, not a value) and never
/// carries anything `op` printed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("1Password could not read {reference}: {}", reason(*.kind))]
pub struct ReferenceError {
    /// What went wrong.
    pub kind: ReferenceErrorKind,
    /// The reference, cut to a sane length.
    pub reference: String,
}

impl ReferenceError {
    fn new(kind: ReferenceErrorKind, reference: &str) -> Self {
        Self {
            kind,
            reference: reference.trim().chars().take(200).collect(),
        }
    }

    /// The reason alone, for places that already name the reference.
    pub fn reason(&self) -> String {
        reason(self.kind)
    }
}

fn reason(kind: ReferenceErrorKind) -> String {
    match kind {
        ReferenceErrorKind::Invalid => {
            "it is not a 1Password reference like op://vault/item/field".into()
        }
        ReferenceErrorKind::NotInstalled => {
            "the 1Password CLI (op) is not installed on this computer".into()
        }
        ReferenceErrorKind::NotSignedIn => "op is not signed in. Unlock the 1Password app or run \
             `op signin`, or give rein's daemon OP_SERVICE_ACCOUNT_TOKEN"
            .into(),
        ReferenceErrorKind::Denied => "the 1Password app did not approve the request".into(),
        ReferenceErrorKind::NotFound => {
            "that vault, item or field does not exist, or this account cannot see it".into()
        }
        ReferenceErrorKind::Unreachable => "the 1Password Connect server did not answer".into(),
        ReferenceErrorKind::Conflict => {
            "both OP_SERVICE_ACCOUNT_TOKEN and OP_CONNECT_HOST are set; set only one".into()
        }
        ReferenceErrorKind::Timeout => format!(
            "op did not answer within {} seconds",
            READ_TIMEOUT.as_secs()
        ),
        ReferenceErrorKind::Empty => "the field is empty".into(),
        ReferenceErrorKind::Failed(Some(code)) => format!("op failed (exit code {code})"),
        ReferenceErrorKind::Failed(None) => "op stopped unexpectedly".into(),
    }
}

/// Sorts `op`'s error output into a kind. The text itself is dropped.
fn classify(stderr: &str, code: Option<i32>) -> ReferenceErrorKind {
    let lower = stderr.to_ascii_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if any(&[
        "not currently signed in",
        "not signed in",
        "no accounts configured",
        "session expired",
        "invalid token",
        "unauthorized",
        "authentication required",
        "you must sign in",
    ]) {
        ReferenceErrorKind::NotSignedIn
    } else if any(&["dismissed", "authorization denied", "authorization timeout"]) {
        ReferenceErrorKind::Denied
    } else if any(&[
        "isn't an item",
        "isn't a vault",
        "isn't a field",
        "could not find",
        "no item found",
        "not found",
        "does not exist",
        "doesn't exist",
    ]) {
        ReferenceErrorKind::NotFound
    } else if any(&[
        "connection refused",
        "no such host",
        "dial tcp",
        "connect server",
        "timed out",
    ]) {
        ReferenceErrorKind::Unreachable
    } else {
        ReferenceErrorKind::Failed(code)
    }
}

/// How the daemon's environment selects a sign-in.
pub fn mode_from(var: impl Fn(&str) -> Option<String>) -> OnePasswordMode {
    let set = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
    let service = set("OP_SERVICE_ACCOUNT_TOKEN");
    let connect = set("OP_CONNECT_HOST") || set("OP_CONNECT_TOKEN");
    match (service, connect) {
        (true, true) => OnePasswordMode::Conflict,
        (true, false) => OnePasswordMode::ServiceAccount,
        (false, true) => OnePasswordMode::Connect,
        (false, false) => OnePasswordMode::Desktop,
    }
}

struct Cached {
    value: Result<Zeroizing<String>, ReferenceErrorKind>,
    read_at: Instant,
}

impl Cached {
    fn fresh(&self) -> bool {
        let ttl = if self.value.is_ok() {
            CACHE_TTL
        } else {
            FAILURE_TTL
        };
        self.read_at.elapsed() < ttl
    }
}

/// The 1Password CLI, as this daemon runs it.
pub struct OnePassword {
    program: OsString,
    /// One `op` at a time: each read may raise an approval prompt, and two at
    /// once would stack them.
    gate: tokio::sync::Mutex<()>,
    cache: Mutex<HashMap<String, Cached>>,
    read_timeout: Duration,
}

impl OnePassword {
    /// The daemon-wide instance, running `op` from `PATH`.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<OnePassword>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| Arc::new(Self::with_program("op"))))
    }

    /// An instance that runs `program` instead of `op` (tests).
    pub fn with_program(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            gate: tokio::sync::Mutex::new(()),
            cache: Mutex::new(HashMap::new()),
            read_timeout: READ_TIMEOUT,
        }
    }

    /// Shortens the read deadline (tests).
    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Forgets every value read so far.
    pub fn invalidate(&self) {
        self.cache().clear();
    }

    /// Forgets every failed read, so the next start asks `op` again.
    pub fn forget_failures(&self) {
        self.cache().retain(|_, cached| cached.value.is_ok());
    }

    fn cached(&self, reference: &OpReference) -> Option<Result<Zeroizing<String>, ReferenceError>> {
        let mut cache = self.cache();
        // An expired value leaves memory as soon as anything looks.
        cache.retain(|_, cached| cached.fresh());
        let cached = cache
            .get(reference.as_str())
            .filter(|cached| cached.fresh())?;
        Some(
            cached
                .value
                .clone()
                .map_err(|kind| ReferenceError::new(kind, reference.as_str())),
        )
    }

    /// Reads one reference, from the cache when it is fresh.
    pub async fn read(&self, reference: &OpReference) -> Result<Zeroizing<String>, ReferenceError> {
        self.read_until(reference, None).await
    }

    /// [`Self::read`], finished by `deadline` when one is given.
    ///
    /// The deadline is passed into the read rather than cancelling it from
    /// outside, so a lookup that was attempted always records how it ended,
    /// a timeout included: the next automatic start finds it cached instead
    /// of raising another 1Password prompt at once. Running out of time
    /// while another read holds the gate attempts nothing and records
    /// nothing; that read records its own outcome.
    async fn read_until(
        &self,
        reference: &OpReference,
        deadline: Option<Instant>,
    ) -> Result<Zeroizing<String>, ReferenceError> {
        let timed_out = || ReferenceError::new(ReferenceErrorKind::Timeout, reference.as_str());
        if let Some(cached) = self.cached(reference) {
            return cached;
        }
        let _gate = match deadline {
            None => self.gate.lock().await,
            Some(deadline) => {
                match tokio::time::timeout_at(deadline.into(), self.gate.lock()).await {
                    Ok(gate) => gate,
                    Err(_) => return Err(timed_out()),
                }
            }
        };
        // Another caller may have read it while this one waited.
        if let Some(cached) = self.cached(reference) {
            return cached;
        }
        let timeout = match deadline {
            None => self.read_timeout,
            Some(deadline) => self
                .read_timeout
                .min(deadline.saturating_duration_since(Instant::now())),
        };
        let value = if timeout.is_zero() {
            Err(timed_out())
        } else {
            self.read_uncached(reference, timeout).await
        };
        // A timeout is remembered like any failure: an unattended approval
        // prompt must not come back on every automatic restart. Settings and
        // an explicit check clear it.
        let mut cache = self.cache();
        cache.retain(|_, cached| cached.fresh());
        cache.insert(
            reference.as_str().to_owned(),
            Cached {
                value: value.clone().map_err(|error| error.kind),
                read_at: Instant::now(),
            },
        );
        value
    }

    async fn read_uncached(
        &self,
        reference: &OpReference,
        timeout: Duration,
    ) -> Result<Zeroizing<String>, ReferenceError> {
        let fail = |kind| ReferenceError::new(kind, reference.as_str());
        if mode_from(|name| std::env::var(name).ok()) == OnePasswordMode::Conflict {
            return Err(fail(ReferenceErrorKind::Conflict));
        }
        let output = self
            .run(&["read", "--no-newline", reference.as_str()], timeout)
            .await
            .map_err(fail)?;
        if !output.success {
            return Err(fail(classify(&output.stderr, output.code)));
        }
        // A secret is passed on verbatim: surrounding whitespace can be part
        // of it. Only an all-blank value counts as empty.
        let value = Zeroizing::new(
            String::from_utf8(output.stdout.to_vec())
                .map_err(|_| fail(ReferenceErrorKind::Failed(output.code)))?,
        );
        if value.trim().is_empty() {
            return Err(fail(ReferenceErrorKind::Empty));
        }
        Ok(value)
    }

    /// Resolves every `op://` value in `values`; other values pass unchanged.
    ///
    /// The first failure stops the start: a server that runs without its
    /// token fails later in a way that is harder to read.
    ///
    /// The values read are held in [`live_values`] until the returned guard
    /// drops: the caller keeps it for as long as the process runs.
    pub async fn resolve_map(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<Resolved, ReferenceError> {
        let mut resolved = BTreeMap::new();
        let mut read = Vec::new();
        for (name, value) in values {
            let value = if is_reference(value) {
                let reference = OpReference::parse(value)?;
                let secret = self.read(&reference).await?;
                read.push(secret.clone());
                secret.to_string()
            } else {
                value.clone()
            };
            resolved.insert(name.clone(), value);
        }
        Ok(Resolved {
            values: resolved,
            guard: live_values().hold(read),
        })
    }

    /// Reads `reference` now, skipping the cache, and says only whether it
    /// worked. It takes at most [`CHECK_DEADLINE`] in all, waiting behind an
    /// earlier read included.
    pub async fn check(&self, reference: &str) -> SecretReferenceCheck {
        self.check_within(reference, CHECK_DEADLINE).await
    }

    async fn check_within(&self, reference: &str, deadline: Duration) -> SecretReferenceCheck {
        let outcome = match OpReference::parse(reference) {
            Ok(reference) => {
                self.cache().remove(reference.as_str());
                self.read_until(&reference, Some(Instant::now() + deadline))
                    .await
                    .map(drop)
            }
            Err(error) => Err(error),
        };
        match outcome {
            Ok(()) => SecretReferenceCheck {
                ok: true,
                problem: None,
            },
            Err(error) => SecretReferenceCheck {
                ok: false,
                problem: Some(error.to_string()),
            },
        }
    }

    /// Whether `op` is installed and signed in. Never reads a secret and
    /// never asks the 1Password app to approve anything new.
    pub async fn status(&self) -> OnePasswordStatus {
        // Someone looking at this page may just have unlocked 1Password.
        self.forget_failures();
        let mode = mode_from(|name| std::env::var(name).ok());
        let mut status = OnePasswordStatus {
            installed: false,
            version: None,
            mode,
            signed_in: None,
            account: None,
            problem: None,
        };
        let version = match self.run(&["--version"], STATUS_TIMEOUT).await {
            Ok(output) => output,
            Err(kind) => {
                status.problem = Some(reason(kind));
                return status;
            }
        };
        status.installed = true;
        status.version = String::from_utf8_lossy(&version.stdout)
            .lines()
            .next()
            .map(|line| line.trim().chars().take(40).collect::<String>())
            .filter(|line| !line.is_empty());
        match mode {
            OnePasswordMode::Conflict => {
                status.problem = Some(reason(ReferenceErrorKind::Conflict));
            }
            // Connect serves `op read` but has no `whoami`.
            OnePasswordMode::Connect => {}
            OnePasswordMode::Desktop | OnePasswordMode::ServiceAccount => {
                match self.run(&["whoami", "--format=json"], STATUS_TIMEOUT).await {
                    Ok(output) if output.success => {
                        status.signed_in = Some(true);
                        status.account =
                            serde_json::from_slice::<serde_json::Value>(&output.stdout)
                                .ok()
                                .and_then(|who| {
                                    who.get("url")
                                        .and_then(|url| url.as_str())
                                        .map(str::to_owned)
                                })
                                .map(|url| {
                                    url.trim_start_matches("https://")
                                        .trim_end_matches('/')
                                        .chars()
                                        .take(120)
                                        .collect()
                                })
                                .filter(|url: &String| !url.is_empty());
                    }
                    Ok(output) => {
                        status.signed_in = Some(false);
                        status.problem =
                            Some(reason(match classify(&output.stderr, output.code) {
                                ReferenceErrorKind::Failed(_) | ReferenceErrorKind::NotFound => {
                                    ReferenceErrorKind::NotSignedIn
                                }
                                other => other,
                            }));
                    }
                    Err(kind) => status.problem = Some(reason(kind)),
                }
            }
        }
        status
    }

    async fn run(&self, args: &[&str], timeout: Duration) -> Result<RunOutput, ReferenceErrorKind> {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .arg("--cache=false")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW: no console flashes up for a background read.
            command.creation_flags(0x0800_0000);
        }
        let child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ReferenceErrorKind::NotInstalled
            } else {
                ReferenceErrorKind::Failed(None)
            }
        })?;
        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| ReferenceErrorKind::Timeout)?
            .map_err(|_| ReferenceErrorKind::Failed(None))?;
        Ok(RunOutput {
            success: output.status.success(),
            code: output.status.code(),
            stdout: Zeroizing::new(output.stdout),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

struct RunOutput {
    success: bool,
    code: Option<i32>,
    stdout: Zeroizing<Vec<u8>>,
    stderr: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_1password_grammar() {
        for good in [
            "op://Private/GitHub/token",
            "op://Private/GitHub token/credential",
            "op://dev/db/admin/password",
            "op://dev/ssh-key/private key?ssh-format=openssh",
            "  op://a.b/c_d/e-f  ",
        ] {
            assert!(OpReference::parse(good).is_ok(), "{good}");
        }
        for bad in [
            "op://",
            "op://vault",
            "op://vault/item",
            "op://vault//field",
            "op://vault/item/field/x/y",
            "op://vault/ item/field",
            "op://vault/item:x/field",
            "op://vault/item/field?",
            "op://vault/item/field?Key=v",
            "https://vault/item/field",
            "op://vault/{{item}}/field",
        ] {
            let error = OpReference::parse(bad).expect_err(bad);
            assert_eq!(error.kind, ReferenceErrorKind::Invalid, "{bad}");
        }
        let long = format!("op://v/i/{}", "f".repeat(MAX_REFERENCE_LENGTH));
        assert!(OpReference::parse(&long).is_err());
    }

    #[test]
    fn modes_follow_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(mode_from(env(&[])), OnePasswordMode::Desktop);
        assert_eq!(
            mode_from(env(&[("OP_SERVICE_ACCOUNT_TOKEN", "x")])),
            OnePasswordMode::ServiceAccount
        );
        assert_eq!(
            mode_from(env(&[("OP_CONNECT_HOST", "h"), ("OP_CONNECT_TOKEN", "t")])),
            OnePasswordMode::Connect
        );
        assert_eq!(
            mode_from(env(&[
                ("OP_SERVICE_ACCOUNT_TOKEN", "x"),
                ("OP_CONNECT_HOST", "h")
            ])),
            OnePasswordMode::Conflict
        );
        assert_eq!(
            mode_from(env(&[("OP_SERVICE_ACCOUNT_TOKEN", " ")])),
            OnePasswordMode::Desktop
        );
    }

    #[test]
    fn classifies_without_keeping_the_text() {
        assert_eq!(
            classify("[ERROR] You are not currently signed in.", Some(1)),
            ReferenceErrorKind::NotSignedIn
        );
        assert_eq!(
            classify(
                "[ERROR] \"GitHub\" isn't an item in the \"Private\" vault",
                Some(1)
            ),
            ReferenceErrorKind::NotFound
        );
        assert_eq!(
            classify("authorization prompt dismissed", Some(1)),
            ReferenceErrorKind::Denied
        );
        assert_eq!(
            classify("boom", Some(3)),
            ReferenceErrorKind::Failed(Some(3))
        );
        let error = ReferenceError::new(ReferenceErrorKind::NotFound, "op://v/i/f");
        assert_eq!(
            error.to_string(),
            "1Password could not read op://v/i/f: that vault, item or field does not exist, or this account cannot see it"
        );
    }

    #[tokio::test]
    async fn a_missing_op_says_so() {
        let op = OnePassword::with_program("rein-test-no-such-op-binary");
        let error = op
            .read(&OpReference::parse("op://v/i/f").unwrap())
            .await
            .expect_err("no op");
        assert_eq!(error.kind, ReferenceErrorKind::NotInstalled);
        let status = op.status().await;
        assert!(!status.installed);
        assert!(status.problem.is_some());
    }

    /// A fake `op` on disk: answers `read` from a table, `whoami` with an
    /// account, and fails like the real one for anything it does not know.
    #[cfg(unix)]
    mod fake_op {
        use std::os::unix::fs::PermissionsExt;

        pub fn install(dir: &std::path::Path, value: &str) -> std::path::PathBuf {
            let path = dir.join("op");
            let script = format!(
                r#"#!/bin/sh
# Every call is counted, so a test can see the cache at work.
echo x >> "{count}"
[ "$1" = "--cache=false" ] || {{ echo "missing --cache=false" >&2; exit 9; }}
shift
case "$1" in
  --version) echo "2.31.0"; exit 0 ;;
  whoami) echo '{{"url":"https://my.1password.com","email":"someone"}}'; exit 0 ;;
  read)
    [ "$2" = "--no-newline" ] || exit 8
    case "$3" in
      "op://Private/GitHub/token") printf '%s' "{value}"; exit 0 ;;
      "op://Private/Empty/field") printf '  '; exit 0 ;;
      "op://Locked/item/field") echo "[ERROR] You are not currently signed in." >&2; exit 1 ;;
      "op://Slow/item/field") sleep 5; exit 0 ;;
      *) echo "[ERROR] isn't an item in the vault" >&2; exit 1 ;;
    esac ;;
esac
exit 2
"#,
                count = dir.join("calls").display(),
            );
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        pub fn calls(dir: &std::path::Path) -> usize {
            std::fs::read_to_string(dir.join("calls"))
                .map(|text| text.lines().count())
                .unwrap_or(0)
        }
    }

    #[cfg(unix)]
    fn runtime_value() -> String {
        // Built at runtime, never a credential-shaped literal.
        ["ghp", &"Ab9".repeat(12)].join("_")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolves_references_and_leaves_other_values() {
        let dir = tempfile::tempdir().unwrap();
        let value = runtime_value();
        let op = OnePassword::with_program(fake_op::install(dir.path(), &value));
        let env = BTreeMap::from([
            (
                "GITHUB_TOKEN".to_owned(),
                "op://Private/GitHub/token".to_owned(),
            ),
            ("PLAIN".to_owned(), "literal".to_owned()),
        ]);
        let resolved = op.resolve_map(&env).await.unwrap();
        assert_eq!(resolved.values["GITHUB_TOKEN"], value);
        assert_eq!(resolved.values["PLAIN"], "literal");
        // The value is scrubbed from what the process prints while it runs,
        // and no longer once its guard drops.
        let printed = format!("token {value} refused");
        assert_eq!(live_values().redact(&printed), "token [redacted] refused");
        drop(resolved.guard);
        assert_eq!(live_values().redact(&printed), printed);
        // A second start within the cache window does not run op again.
        let before = fake_op::calls(dir.path());
        op.resolve_map(&env).await.unwrap();
        assert_eq!(fake_op::calls(dir.path()), before);
        // A check always reads fresh.
        assert!(op.check("op://Private/GitHub/token").await.ok);
        assert_eq!(fake_op::calls(dir.path()), before + 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failures_name_the_reference_and_never_a_value() {
        let dir = tempfile::tempdir().unwrap();
        let value = runtime_value();
        let op = OnePassword::with_program(fake_op::install(dir.path(), &value))
            .with_read_timeout(Duration::from_millis(300));
        let read = |reference: &'static str| {
            let op = &op;
            async move {
                op.read(&OpReference::parse(reference).unwrap())
                    .await
                    .expect_err(reference)
            }
        };
        assert_eq!(
            read("op://Locked/item/field").await.kind,
            ReferenceErrorKind::NotSignedIn
        );
        assert_eq!(
            read("op://Private/Missing/field").await.kind,
            ReferenceErrorKind::NotFound
        );
        assert_eq!(
            read("op://Private/Empty/field").await.kind,
            ReferenceErrorKind::Empty
        );
        assert_eq!(
            read("op://Slow/item/field").await.kind,
            ReferenceErrorKind::Timeout
        );
        let check = op.check("op://Locked/item/field").await;
        assert!(!check.ok);
        let problem = check.problem.unwrap();
        assert!(problem.contains("op://Locked/item/field"), "{problem}");
        assert!(
            !problem.contains("[ERROR]"),
            "op's own text is dropped: {problem}"
        );
        let invalid = op.check("op://nope").await;
        assert!(!invalid.ok);
        // A failed read is remembered for a while, so a server retrying its
        // start does not raise a new prompt each time ...
        let before = fake_op::calls(dir.path());
        read("op://Locked/item/field").await;
        assert_eq!(fake_op::calls(dir.path()), before);
        // ... until Settings asks again.
        op.forget_failures();
        read("op://Locked/item/field").await;
        assert_eq!(fake_op::calls(dir.path()), before + 1);
        // A timeout is remembered like any failure, so an unattended prompt
        // does not come back on the next automatic restart ...
        read("op://Slow/item/field").await;
        let slow_calls = fake_op::calls(dir.path());
        assert_eq!(
            read("op://Slow/item/field").await.kind,
            ReferenceErrorKind::Timeout
        );
        assert_eq!(fake_op::calls(dir.path()), slow_calls);
        // ... until Settings or a check asks again.
        op.forget_failures();
        read("op://Slow/item/field").await;
        assert_eq!(fake_op::calls(dir.path()), slow_calls + 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_waiting_behind_another_read_ends_by_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let op = Arc::new(OnePassword::with_program(fake_op::install(dir.path(), "v")));
        // A slow read holds the gate ...
        let slow = {
            let op = Arc::clone(&op);
            tokio::spawn(async move {
                op.read(&OpReference::parse("op://Slow/item/field").unwrap())
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        // ... and a check queued behind it still answers in time.
        let started = Instant::now();
        let check = op
            .check_within("op://Private/GitHub/token", Duration::from_millis(400))
            .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!check.ok);
        assert!(check.problem.unwrap().contains("did not answer"));
        slow.abort();
    }

    /// GPT P1: a check whose deadline ends inside the read (after waiting
    /// behind another one) still records the timeout, so the next automatic
    /// start runs no new `op` and raises no new prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_that_runs_out_of_time_mid_read_caches_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let op = OnePassword::with_program(fake_op::install(dir.path(), "v"));
        let started = Instant::now();
        let check = op
            .check_within("op://Slow/item/field", Duration::from_millis(400))
            .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!check.ok);
        let calls = fake_op::calls(dir.path());
        assert_eq!(calls, 1);
        let next = op
            .read(&OpReference::parse("op://Slow/item/field").unwrap())
            .await
            .expect_err("cached");
        assert_eq!(next.kind, ReferenceErrorKind::Timeout);
        assert_eq!(fake_op::calls(dir.path()), calls, "op ran again");
    }

    #[test]
    fn expired_values_leave_the_cache_when_anything_looks() {
        let op = OnePassword::with_program("unused");
        op.cache().insert(
            "op://a/b/c".into(),
            Cached {
                value: Ok(Zeroizing::new("stale".into())),
                read_at: Instant::now() - CACHE_TTL - Duration::from_secs(1),
            },
        );
        op.cache().insert(
            "op://a/b/d".into(),
            Cached {
                value: Err(ReferenceErrorKind::Timeout),
                read_at: Instant::now(),
            },
        );
        assert!(
            op.cached(&OpReference::parse("op://a/b/d").unwrap())
                .is_some()
        );
        assert_eq!(op.cache().len(), 1, "the expired value stayed in memory");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn status_reports_install_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let op = OnePassword::with_program(fake_op::install(dir.path(), "v"));
        let status = op.status().await;
        assert!(status.installed);
        assert_eq!(status.version.as_deref(), Some("2.31.0"));
        // The test process has no 1Password variables, so this is Desktop
        // unless the machine running the tests sets them.
        if status.mode == OnePasswordMode::Desktop {
            assert_eq!(status.signed_in, Some(true));
            assert_eq!(status.account.as_deref(), Some("my.1password.com"));
        }
    }
}
