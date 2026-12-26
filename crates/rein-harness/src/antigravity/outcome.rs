//! What agy's own conversation log says about a turn it ended (ADR-213).
//!
//! agy settles `session/prompt` with `end_turn` even when the turn died
//! upstream: a network drop, a 502 or 404, a quota error, a Google account
//! that needs verifying, or a saved thinking block the model now rejects. The
//! error is written only as an error step in agy's per-session SQLite log,
//! `<app-data-dir>/conversations/<sessionId>.db`.
//!
//! The adapter notes the log's last step index before each prompt and, after
//! a completed `end_turn` or a quota `refusal`, reads the steps that prompt
//! added. The last reply or error step decides: an error step is classified
//! into a usage limit or a failure, a finished reply that asks for no tool
//! means the model answered. Everything here is
//! read-only and fails open: a missing, locked, linked or unfamiliar log leaves
//! the turn as agy reported it, and the empty-reply fallback (ADR-199) still
//! applies.
//!
//! The format is agy-internal. Checked against agy 1.6.1 (table `steps`, with
//! `idx`, `step_type`, `status`, `step_payload` and `error_details` columns,
//! and an error step it wrote for a refused connection) and against t3code's
//! `AntigravityTurnOutcome.ts`, whose error payload fixtures were trimmed from
//! real agy 1.4/1.5 failures.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{ConnectOptions, Connection, Row};

use super::{ENV_APP_DATA_DIR, ENV_GEMINI_DIR};
use crate::acp::{LoggedOutcome, TurnOutcomeLog};

/// `CORTEX_STEP_TYPE_PLANNER_RESPONSE`: the model answered.
const PLANNER_RESPONSE_STEP: i64 = 15;
/// `CORTEX_STEP_TYPE_ERROR_MESSAGE`: the turn stopped on an error.
const ERROR_STEP: i64 = 17;
/// `CORTEX_STEP_STATUS_DONE`.
const DONE_STATUS: i64 = 3;
/// The harness error leads the payload; a Go stack trace follows it.
const MAX_ERROR_BYTES: i64 = 16 * 1024;
/// The largest reply step checked for tool calls (t3code's per-step cap).
const MAX_PLANNER_BYTES: i64 = 1024 * 1024;
/// `CortexStep.planner_response` in agy's trajectory protos.
const STEP_PLANNER_RESPONSE_FIELD: u64 = 20;
/// `PlannerResponse.tool_calls`.
const PLANNER_TOOL_CALLS_FIELD: u64 = 7;
/// How long a read waits for agy's own write lock.
const BUSY_TIMEOUT: Duration = Duration::from_millis(100);
/// The longest provider message a failure row repeats.
const MAX_MESSAGE_CHARS: usize = 300;

/// A quota limit, also what agy's bare `refusal` stop reason means.
pub(crate) const QUOTA_MESSAGE: &str = "You have reached your Antigravity quota for this period.";
const HISTORY_REJECTED_MESSAGE: &str = "Antigravity's saved conversation can no longer be sent to \
     the model. The next message starts a fresh Antigravity session with this thread's context.";
const MEDIA_REJECTED_MESSAGE: &str = "Antigravity's saved conversation holds an empty or damaged \
     image or file and can no longer be sent to the model. The next message starts a fresh \
     Antigravity session with this thread's context.";
const MEDIA_BUDGET_MESSAGE: &str = "Antigravity's saved conversation holds more images, audio or \
     video than it can send to the model. The next message starts a fresh Antigravity session with \
     this thread's context.";
/// agy refuses a history whose inline media outgrew its request budget.
const MEDIA_BUDGET_ERROR: &str = "mediaresolve: request inline media budget exceeded";
const VERIFICATION_MESSAGE: &str = "Antigravity needs you to verify your Google account. Run agy \
     on this computer to verify it, then retry this turn.";
const NETWORK_MESSAGE: &str =
    "There was a network issue connecting to Antigravity. Retry this turn.";
const IDLE_TIMEOUT_MESSAGE: &str =
    "Antigravity timed out waiting for a response from the server. Retry this turn.";
const GENERIC_MESSAGE: &str = "Antigravity stopped this turn because of an error.";

/// agy's conversation log for one ACP session.
#[derive(Clone, Debug)]
pub(crate) struct ConversationLog {
    /// The profile folder agy writes (`--app-data-dir`), as configured.
    app_data: PathBuf,
    /// The ACP session id, which names the log file.
    session_id: String,
}

impl ConversationLog {
    /// The log of `session_id` in the profile the adapter launches agy with,
    /// or `None` when the id is not a plain file name or no home is known.
    pub(crate) fn locate(
        env_overrides: &BTreeMap<String, String>,
        home: Option<PathBuf>,
        session_id: &str,
    ) -> Option<Self> {
        let plain = !session_id.is_empty()
            && session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !plain {
            return None;
        }
        Some(Self {
            app_data: app_data_dir(env_overrides, home)?,
            session_id: session_id.to_owned(),
        })
    }

    /// The log file, proved to sit at its literal path below the canonical
    /// profile with no link on the way: a link could point at another
    /// session's log. `Ok(None)` is a log this session has not written yet;
    /// `Err` is anything that is not this session's own file.
    async fn file(&self) -> Result<Option<PathBuf>, ()> {
        let root = tokio::fs::canonicalize(&self.app_data)
            .await
            .map_err(|_| ())?;
        let conversations = root.join("conversations");
        let meta = tokio::fs::symlink_metadata(&conversations)
            .await
            .map_err(|_| ())?;
        if !meta.is_dir() {
            return Err(());
        }
        let file = conversations.join(format!("{}.db", self.session_id));
        let meta = match tokio::fs::symlink_metadata(&file).await {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        };
        if !meta.is_file() {
            return Err(());
        }
        match tokio::fs::canonicalize(&file).await {
            Ok(real) if real == file => Ok(Some(file)),
            _ => Err(()),
        }
    }
}

#[async_trait]
impl TurnOutcomeLog for ConversationLog {
    async fn mark(&self) -> Option<i64> {
        let file = match self.file().await {
            Ok(Some(file)) => file,
            // The prompt creates the log.
            Ok(None) => return Some(-1),
            Err(()) => {
                tracing::debug!(
                    target: "rein_harness::antigravity",
                    "agy's conversation log is not this session's own file; not checking turns"
                );
                return None;
            }
        };
        let read = read_steps(&file, |connection| {
            Box::pin(async move {
                let row = sqlx::query("SELECT max(idx) FROM steps")
                    .fetch_one(connection)
                    .await?;
                Ok(row.try_get::<Option<i64>, _>(0)?.unwrap_or(-1))
            })
        })
        .await;
        match read {
            Ok(Some(mark)) => Some(mark),
            // No `steps` table yet: nothing was written before this prompt.
            Ok(None) => Some(-1),
            Err(()) => None,
        }
    }

    async fn outcome(&self, mark: i64) -> LoggedOutcome {
        let Ok(Some(file)) = self.file().await else {
            return LoggedOutcome::Unknown;
        };
        let read = read_steps(&file, |connection| {
            Box::pin(async move { last_step_after(connection, mark).await })
        })
        .await;
        match read {
            Ok(Some(Some(step))) => classify(&step, Utc::now()),
            Ok(_) => LoggedOutcome::Unknown,
            Err(()) => {
                tracing::debug!(
                    target: "rein_harness::antigravity",
                    "could not read agy's conversation log after the turn"
                );
                LoggedOutcome::Unknown
            }
        }
    }
}

/// The profile folder `agy acp` writes, as the adapter launches it.
///
/// `--gemini-dir` defaults to `.gemini` under the home folder and
/// `--app-data-dir` to `antigravity-cli` under the Gemini folder; a relative
/// value is relative to the same place.
fn app_data_dir(
    env_overrides: &BTreeMap<String, String>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    let set = |name: &str| {
        env_overrides
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let app_data = set(ENV_APP_DATA_DIR);
    if let Some(dir) = app_data.as_ref().filter(|dir| dir.is_absolute()) {
        return Some(dir.clone());
    }
    // A home the session overrides is the one agy sees.
    let home = || {
        ["HOME", "USERPROFILE"]
            .iter()
            .find_map(|name| set(name))
            .or(home)
    };
    let gemini = match set(ENV_GEMINI_DIR) {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => home()?.join(dir),
        None => home()?.join(".gemini"),
    };
    Some(gemini.join(app_data.unwrap_or_else(|| PathBuf::from("antigravity-cli"))))
}

type ReadFuture<'c, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, sqlx::Error>> + Send + 'c>>;

/// Opens `file` read-only and runs `read` when it has a `steps` table.
/// `Ok(None)` is a log without one.
async fn read_steps<T>(
    file: &Path,
    read: impl for<'c> FnOnce(&'c mut SqliteConnection) -> ReadFuture<'c, T>,
) -> Result<Option<T>, ()> {
    let options = SqliteConnectOptions::from_str("sqlite:")
        .map_err(|_| ())?
        .filename(file)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(BUSY_TIMEOUT)
        .disable_statement_logging();
    let mut connection = options.connect().await.map_err(|_| ())?;
    let result = async {
        let has_steps =
            sqlx::query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'")
                .fetch_optional(&mut connection)
                .await?
                .is_some();
        if !has_steps {
            return Ok(None);
        }
        read(&mut connection).await.map(Some)
    }
    .await;
    let _ = connection.close().await;
    result.map_err(|_: sqlx::Error| ())
}

/// The last reply or error step after `mark`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LastStep {
    kind: i64,
    /// A reply step that finished the turn: done, in the protobuf format and
    /// with no tool call still to run (t3code's `plannerFinal`).
    final_reply: bool,
    /// The error payload and details, lossily decoded.
    text: String,
    /// A reply step was written this turn.
    reached_model: bool,
}

/// Reads the last reply (15) or error (17) step after `mark`. Bookkeeping and
/// tool steps after it (agy 1.6 writes some) neither answer nor fail a turn.
async fn last_step_after(
    connection: &mut SqliteConnection,
    mark: i64,
) -> Result<Option<LastStep>, sqlx::Error> {
    let columns: Vec<String> = sqlx::query("SELECT name FROM pragma_table_info('steps')")
        .fetch_all(&mut *connection)
        .await?
        .iter()
        .filter_map(|row| row.try_get::<String, _>(0).ok())
        .collect();
    let has = |name: &str| columns.iter().any(|column| column == name);
    if !has("idx") || !has("step_type") {
        return Ok(None);
    }
    let status = if has("status") { "status" } else { "NULL" };
    let payload = if has("step_payload") {
        "substr(step_payload, 1, ?1)"
    } else {
        "NULL"
    };
    let details = if has("error_details") {
        "substr(error_details, 1, ?1)"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT idx, step_type, {status}, {payload}, {details} FROM steps \
         WHERE idx > ?2 AND step_type IN (?3, ?4) ORDER BY idx DESC LIMIT 1"
    );
    let Some(row) = sqlx::query(&sql)
        .bind(MAX_ERROR_BYTES)
        .bind(mark)
        .bind(PLANNER_RESPONSE_STEP)
        .bind(ERROR_STEP)
        .fetch_optional(&mut *connection)
        .await?
    else {
        return Ok(None);
    };
    let idx: i64 = row.try_get(0)?;
    let kind: i64 = row.try_get(1)?;
    let status: Option<i64> = row.try_get(2)?;
    let blob = |index: usize| -> Option<Vec<u8>> { row.try_get::<Option<Vec<u8>>, _>(index).ok()? };
    let mut text = String::new();
    for part in [blob(3), blob(4)].into_iter().flatten() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&part));
    }
    let reached_model = kind == PLANNER_RESPONSE_STEP
        || sqlx::query("SELECT 1 FROM steps WHERE idx > ?1 AND step_type = ?2 LIMIT 1")
            .bind(mark)
            .bind(PLANNER_RESPONSE_STEP)
            .fetch_optional(&mut *connection)
            .await?
            .is_some();
    // A reply still being written (or cancelled) vouches for nothing.
    let mut final_reply =
        kind == PLANNER_RESPONSE_STEP && status.is_none_or(|status| status == DONE_STATUS);
    // A done reply that still asks for a tool expects the tool to run, not the
    // turn to end; one this reader cannot decode is no proof either.
    if final_reply && has("step_format") {
        let full = if has("step_payload") {
            "CASE WHEN length(step_payload) <= ?2 THEN step_payload END"
        } else {
            "NULL"
        };
        let row = sqlx::query(&format!(
            "SELECT step_format, {full} FROM steps WHERE idx = ?1"
        ))
        .bind(idx)
        .bind(MAX_PLANNER_BYTES)
        .fetch_optional(&mut *connection)
        .await?;
        final_reply = row.is_some_and(|row| {
            let format: Option<i64> = row.try_get(0).ok().flatten();
            let payload: Option<Vec<u8>> = row.try_get(1).ok().flatten();
            format == Some(0)
                && payload.is_some_and(|payload| planner_has_tool_calls(&payload) == Some(false))
        });
    }
    Ok(Some(LastStep {
        kind,
        final_reply,
        text,
        reached_model,
    }))
}

/// The length-delimited fields of a protobuf message, or `None` when it is
/// not one (t3code `protoFields`).
fn proto_fields(bytes: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *bytes.get(*at)?;
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    let mut fields = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let key = varint(bytes, &mut at)?;
        let skip = match key & 7 {
            0 => {
                varint(bytes, &mut at)?;
                0
            }
            1 => 8,
            5 => 4,
            2 => {
                let length = usize::try_from(varint(bytes, &mut at)?).ok()?;
                let end = at.checked_add(length).filter(|end| *end <= bytes.len())?;
                fields.push((key >> 3, &bytes[at..end]));
                at = end;
                0
            }
            _ => return None,
        };
        at = at.checked_add(skip).filter(|end| *end <= bytes.len())?;
    }
    Some(fields)
}

/// Whether a reply step's payload asks for tool calls, or `None` when it
/// cannot be read (t3code `antigravityPlannerStepHasToolCalls`).
fn planner_has_tool_calls(payload: &[u8]) -> Option<bool> {
    let planner = proto_fields(payload)?
        .into_iter()
        .find(|(field, _)| *field == STEP_PLANNER_RESPONSE_FIELD)?
        .1;
    Some(
        proto_fields(planner)?
            .iter()
            .any(|(field, _)| *field == PLANNER_TOOL_CALLS_FIELD),
    )
}

/// What a turn's last reply or error step means.
fn classify(step: &LastStep, now: DateTime<Utc>) -> LoggedOutcome {
    if step.kind == PLANNER_RESPONSE_STEP {
        return if step.final_reply {
            LoggedOutcome::Answered
        } else {
            LoggedOutcome::Unknown
        };
    }
    classify_error(&step.text, step.reached_model, now)
}

/// Maps an error step's text to a limit or a failure (t3code
/// `AntigravityTurnOutcome.turnFailure`).
fn classify_error(text: &str, reached_model: bool, now: DateTime<Utc>) -> LoggedOutcome {
    let api = api_error(text).or_else(|| status_error(text));
    let failed = |message: String, retryable: bool| LoggedOutcome::Failed {
        message,
        retryable,
        history_rejected: false,
    };
    if quota_exhausted(text) {
        return LoggedOutcome::Limited {
            message: QUOTA_MESSAGE.into(),
            reset_at: reset_at(text, now),
        };
    }
    if invalid_thinking_signature(text) {
        return LoggedOutcome::Failed {
            message: HISTORY_REJECTED_MESSAGE.into(),
            retryable: true,
            history_rejected: true,
        };
    }
    // Media the model or agy itself refuses sits in the saved conversation,
    // so every later prompt would fail the same way.
    let rejected_media = if text.contains(MEDIA_BUDGET_ERROR) {
        Some(MEDIA_BUDGET_MESSAGE)
    } else if api.as_ref().is_some_and(|api| invalid_media(text, api)) {
        Some(MEDIA_REJECTED_MESSAGE)
    } else {
        None
    };
    if let Some(message) = rejected_media {
        return LoggedOutcome::Failed {
            message: message.into(),
            retryable: true,
            history_rejected: true,
        };
    }
    if verification_required(text) {
        return failed(VERIFICATION_MESSAGE.into(), false);
    }
    let Some(api) = api else {
        if text.contains("request failed: stream idle timeout") {
            return failed(IDLE_TIMEOUT_MESSAGE.into(), true);
        }
        if text.contains("There was a network issue connecting to the server, please try again.")
            || transport_error(text)
        {
            return failed(NETWORK_MESSAGE.into(), true);
        }
        return failed(GENERIC_MESSAGE.into(), true);
    };
    let message = format!(
        "Antigravity stopped the turn: {}",
        truncate(api.message.trim(), MAX_MESSAGE_CHARS)
    );
    if api.http == 429 || api.status == "RESOURCE_EXHAUSTED" {
        return LoggedOutcome::Limited {
            message,
            reset_at: reset_at(text, now),
        };
    }
    // A 404 before the model answered is an unknown or unentitled model; after
    // it, a transient edge error.
    let transient_not_found = api.http == 404 && reached_model;
    failed(message, transient_not_found || api.http >= 500)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// A Google API error as agy's Go harness renders it.
#[derive(Debug, PartialEq, Eq)]
struct ApiError {
    http: u16,
    message: String,
    status: String,
}

fn three_digits(text: &str) -> Option<u16> {
    let digits = text.get(..3)?;
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

/// `Error NNN, Message: <message>, Status: <STATUS or "NNN Reason">`. A
/// message stops at the next error, so a nested error starts its own match.
fn api_error(text: &str) -> Option<ApiError> {
    const MESSAGE: &str = ", Message: ";
    const STATUS: &str = ", Status: ";
    let mut search = 0;
    while let Some(found) = text[search..].find("Error ") {
        let start = search + found;
        search = start + "Error ".len();
        let rest = &text[search..];
        let Some(http) = three_digits(rest) else {
            continue;
        };
        let Some(after) = rest[3..].strip_prefix(MESSAGE) else {
            continue;
        };
        let Some(end) = after.find(STATUS) else {
            continue;
        };
        let message = &after[..end];
        // A later error inside the message is its own match.
        if message.match_indices("Error ").any(|(at, _)| {
            let tail = &message[at + 6..];
            three_digits(tail).is_some() && tail[3..].starts_with(MESSAGE)
        }) {
            continue;
        }
        let status_text = &after[end + STATUS.len()..];
        let status: String = if three_digits(status_text).is_some() {
            status_text
                .chars()
                .take_while(|c| *c != ',' && *c != '\n')
                .collect()
        } else {
            status_text
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                .collect()
        };
        if status.is_empty() {
            continue;
        }
        return Some(ApiError {
            http,
            message: message.to_owned(),
            status,
        });
    }
    None
}

/// agy 1.5 with a Google account: `STATUS (code NNN): message`.
fn status_error(text: &str) -> Option<ApiError> {
    const CODE: &str = " (code ";
    for (at, _) in text.match_indices(CODE) {
        let status: String = text[..at]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_uppercase() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if status.is_empty() {
            continue;
        }
        let rest = &text[at + CODE.len()..];
        let Some(http) = three_digits(rest) else {
            continue;
        };
        let Some(message) = rest[3..].strip_prefix("): ") else {
            continue;
        };
        let message: String = message.chars().take_while(|c| !c.is_control()).collect();
        if message.is_empty() {
            continue;
        }
        return Some(ApiError {
            http,
            message,
            status,
        });
    }
    None
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `text[at..]` starts at a word boundary.
fn word_start(text: &str, at: usize) -> bool {
    !text[..at].chars().next_back().is_some_and(is_word)
}

/// The value after `key` in a Go map (`key:value`) or JSON (`"key": "value"`),
/// cut at a space, `]`, `"`, `,` or `}`.
fn keyed_value<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    for (at, _) in text.match_indices(key) {
        if !word_start(text, at) {
            continue;
        }
        let rest = &text[at + key.len()..];
        let rest = rest.strip_prefix('"').unwrap_or(rest).trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ']' | '"' | ',' | '}'))
            .unwrap_or(rest.len());
        if end > 0 {
            return Some(&rest[..end]);
        }
    }
    None
}

/// `reason:QUOTA_EXHAUSTED` or `"reason": "QUOTA_EXHAUSTED"`. A protobuf
/// field tag or control byte can follow the value directly, so any non-word
/// character ends it.
fn quota_exhausted(text: &str) -> bool {
    let mut rest = text;
    while let Some(value) = keyed_value(rest, "reason") {
        if value
            .strip_prefix("QUOTA_EXHAUSTED")
            .is_some_and(|tail| !tail.starts_with(is_word))
        {
            return true;
        }
        let consumed = value.as_ptr() as usize - rest.as_ptr() as usize + value.len();
        rest = &rest[consumed..];
    }
    false
}

/// Claude rejects a saved thinking block without a valid signature, and keeps
/// rejecting every later prompt of that session.
fn invalid_thinking_signature(text: &str) -> bool {
    for (at, _) in text.match_indices("messages.") {
        if !word_start(text, at) {
            continue;
        }
        let rest = &text[at + "messages.".len()..];
        let Some(rest) = skip_digits(rest).and_then(|rest| rest.strip_prefix(".content.")) else {
            continue;
        };
        let Some(rest) = skip_digits(rest) else {
            continue;
        };
        if rest.starts_with(".thinking.signature: Field required")
            || rest.starts_with(": Invalid `signature` in `thinking` block")
        {
            return true;
        }
    }
    false
}

fn skip_digits(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    (rest.len() < text.len()).then_some(rest)
}

/// Google's 403 `VALIDATION_REQUIRED` body: the account must be verified in
/// a browser before Cloud Code serves it again.
fn verification_required(text: &str) -> bool {
    has_error_info(text, 403, "PERMISSION_DENIED", |detail| {
        detail["domain"] == "cloudcode-pa.googleapis.com"
            && detail["reason"] == "VALIDATION_REQUIRED"
    })
}

/// Gemini's 400 for a saved media item that is empty, corrupted or
/// malformed. A 400 that only quotes the reason is not one.
fn invalid_media(text: &str, api: &ApiError) -> bool {
    if api.http != 400 || api.status != "INVALID_ARGUMENT" {
        return false;
    }
    const MESSAGE: &str =
        "Unable to process input: the file or media data is empty, corrupted, or malformed.";
    const DETAILS: &str = "Status: INVALID_ARGUMENT, Details: [map[";
    api.message.trim_start().starts_with(MESSAGE)
        || text.match_indices(DETAILS).any(|(at, _)| {
            let details = text[at + DETAILS.len()..]
                .lines()
                .next()
                .unwrap_or_default();
            details
                .match_indices("reason:INVALID_MEDIA")
                .any(|(at, reason)| {
                    word_start(details, at) && !details[at + reason.len()..].starts_with(is_word)
                })
        })
        || has_error_info(text, 400, "INVALID_ARGUMENT", |detail| {
            detail["reason"] == "INVALID_MEDIA"
        })
}

/// Whether `text` holds a Google API error body with this code and status
/// and an `ErrorInfo` detail that `matches`.
fn has_error_info(
    text: &str,
    code: u16,
    status: &str,
    matches: impl Fn(&serde_json::Value) -> bool,
) -> bool {
    let mut search = 0;
    while let Some(found) = text[search..].find('{') {
        let start = search + found;
        search = start + 1;
        let after = text[start + 1..].trim_start();
        if !after.starts_with("\"error\"") {
            continue;
        }
        let Some(json) = balanced_object(&text[start..]) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
            continue;
        };
        let error = &value["error"];
        if error["code"] != code || error["status"] != status {
            continue;
        }
        let Some(details) = error["details"].as_array() else {
            continue;
        };
        if details.iter().any(|detail| {
            detail["@type"] == "type.googleapis.com/google.rpc.ErrorInfo" && matches(detail)
        }) {
            return true;
        }
    }
    false
}

/// The JSON object that opens `text`, by brace balance outside strings.
fn balanced_object(text: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&text[..=at]);
                }
            }
            _ => {}
        }
    }
    None
}

/// A transport drop Go's HTTP client or agy's stream reader wrote without an
/// HTTP status. Protobuf field tags can follow the text directly, so a cause
/// only needs a non-letter after it.
fn transport_error(text: &str) -> bool {
    const CAUSES: &[&str] = &[
        "unexpected EOF",
        "EOF",
        "connection reset by peer",
        "broken pipe",
        "network is unreachable",
        "no such host",
        "TLS handshake timeout",
        "i/o timeout",
        "context deadline exceeded",
        "connection refused",
        "use of closed network connection",
    ];
    let mut tails = Vec::new();
    for (at, lead) in text.match_indices("stream reading error: ") {
        if word_start(text, at) {
            tails.push(&text[at + lead.len()..]);
        }
    }
    // agy 1.5 writes `request failed: Post "…": EOF`; agy 1.6.1 writes
    // `doRequest: error sending request: Post "…": dial tcp …: connection refused`.
    let leads = text
        .match_indices("request failed: ")
        .chain(text.match_indices("error sending request: "));
    for (at, lead) in leads {
        if !word_start(text, at) {
            continue;
        }
        let rest = &text[at + lead.len()..];
        let Some(rest) = rest
            .strip_prefix("Post \"")
            .or_else(|| rest.strip_prefix("Get \""))
        else {
            continue;
        };
        if !(rest.starts_with("http://") || rest.starts_with("https://")) {
            continue;
        }
        let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
        let Some(close) = line.find('"').filter(|close| *close <= 512) else {
            continue;
        };
        if let Some(tail) = line[close..].strip_prefix("\": ") {
            tails.push(tail);
        }
    }
    tails.into_iter().any(|tail| {
        let line = &tail[..tail.find('\n').unwrap_or(tail.len())];
        let window = match line.char_indices().nth(256 + 40) {
            Some((cut, _)) => &line[..cut],
            None => line,
        };
        CAUSES.iter().any(|cause| {
            window.match_indices(cause).any(|(at, _)| {
                let before_ok = !window[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                let after_ok = !window[at + cause.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
                before_ok && after_ok
            })
        })
    })
}

/// When the limit resets: the quota's own timestamp, else a quota reset delay,
/// a retry delay or agy's "Resets in" from `now`.
fn reset_at(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let Some(stamp) = keyed_value(text, "quotaResetTimeStamp")
        && let Ok(at) = DateTime::parse_from_rfc3339(stamp)
    {
        return Some(at.with_timezone(&Utc));
    }
    let delay = keyed_value(text, "quotaResetDelay")
        .and_then(go_duration)
        .or_else(|| keyed_value(text, "retryDelay").and_then(go_duration))
        .or_else(|| resets_in(text))?;
    (delay > Duration::ZERO)
        .then(|| chrono::Duration::from_std(delay).ok())
        .flatten()
        .and_then(|delay| now.checked_add_signed(delay))
}

/// agy 1.5's "… Resets in 4m42s." in the message.
fn resets_in(text: &str) -> Option<Duration> {
    for (at, lead) in text.match_indices("Resets in ") {
        if !word_start(text, at) {
            continue;
        }
        let rest = &text[at + lead.len()..];
        let end = rest
            .find(|c: char| {
                !(c.is_ascii_digit() || matches!(c, '.' | 'n' | 'u' | 'µ' | 'μ' | 'm' | 's' | 'h'))
            })
            .unwrap_or(rest.len());
        // A trailing `.` ends the sentence.
        let candidate = rest[..end].trim_end_matches('.');
        let after = &rest[candidate.len()..];
        let ends = after.chars().next().is_none_or(|c| !is_word(c))
            && !after
                .strip_prefix('.')
                .is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_digit()));
        if ends && let Some(duration) = go_duration(candidate) {
            return Some(duration);
        }
    }
    None
}

/// A Go `time.Duration` string such as `1h2m3.5s` or `3600s`.
fn go_duration(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut total = 0f64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let amount: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (unit, seconds) = [
            ("ns", 1e-9),
            ("us", 1e-6),
            ("µs", 1e-6),
            ("μs", 1e-6),
            ("ms", 1e-3),
            ("h", 3600.0),
            ("m", 60.0),
            ("s", 1.0),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))?;
        rest = &rest[unit.len()..];
        total += amount * seconds;
    }
    (0.0..1e10)
        .contains(&total)
        .then(|| Duration::from_secs_f64(total))
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod tests;
