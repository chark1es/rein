//! Importing the conversations Claude Code and Codex already saved.
//!
//! Discovery is read-only and bounded: at most 100 conversations and 4 GiB per
//! project per attempt, and one conversation at a time as a stream. The
//! parsers in [`claude`] and [`codex`] own the two on-disk formats; this module
//! groups what they find by git checkout, turns a selected group into real
//! threads, and reports progress.
//!
//! Nothing here invents data: a project appears only when a real transcript
//! names its folder, and a conversation appears only when its file parses.

mod cache;
mod claude;
mod codex;
mod input;
mod names;
mod record;
pub(crate) mod registration;
mod session;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rein_protocol::{
    HostId, ImportEvent, ImportProgress, ImportProject, ImportScan, ImportSource, MessageRole,
    ProtoError, ProtoErrorCode, ThreadId,
};
use tokio::sync::{Mutex, broadcast};

use self::input::Budget;
use crate::journal::Journal;
use crate::process_tree::Cancel;
use crate::projects::ProjectService;
use crate::threads::{ImportedThreadMessage, NewImportedThread, ThreadManager};

/// Conversations read per project per attempt.
pub const MAX_CONVERSATIONS_PER_PROJECT: u32 = 100;

/// Bytes of transcripts read per project per attempt.
pub const MAX_PROJECT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// A single transcript larger than this is never imported.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Shared by both harnesses, only for looking beyond the ordinary preview.
const FOLDER_SEARCH_BYTES: u64 = 256 * 1024 * 1024;

/// Kept text and metadata may not exceed this per conversation.
pub const MAX_KEPT_BYTES: usize = 32 * 1024 * 1024;

/// Message records in one transcript before it is skipped entirely.
pub const MAX_RECORDS: usize = 100_000;

/// Most messages kept from one conversation.
pub const MAX_KEPT_MESSAGES: usize = 200;

/// How recent a project must be to be offered already checked.
const RECOMMENDED_AGE_DAYS: i64 = 30;

/// How many conversations a recommended project needs.
const RECOMMENDED_CONVERSATIONS: u32 = 3;

/// Remember a bounded number of failed attempts, only to give other
/// transcripts priority on the next attempt. Never treat a failure as a claim.
const MAX_DEFERRED: usize = 2_000;

/// A candidate transcript on disk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Candidate {
    source: ImportSource,
    path: PathBuf,
    size: u64,
    mtime: DateTime<Utc>,
}

impl Candidate {
    /// Codex appends a rollout id to a rewind. Coarse filesystem times
    /// can put it in the same tick as its original. Within that tick prefer
    /// rewinds, then the latest timestamp and rollout id in their names.
    fn rewind_name(&self) -> Option<&str> {
        if self.source != ImportSource::Codex {
            return None;
        }
        let name = codex::rollout_stem(self.path.file_name()?.to_str()?)?;
        let (base, rollout) = name.rsplit_once('_')?;
        (!base.is_empty() && !rollout.is_empty()).then_some(name)
    }

    fn rewind_session(&self) -> Option<&str> {
        // rollout-YYYY-MM-DDTHH-MM-SS-<thread>_<rollout>.jsonl[.zst]
        let base = self
            .rewind_name()?
            .rsplit_once('_')?
            .0
            .strip_prefix("rollout-")?;
        let id = base.get(19..)?.strip_prefix('-')?;
        (!id.is_empty()).then_some(id)
    }
}

/// Only an ordering hint. A collision can delay a retry, never suppress a
/// file or establish identity. Keep a small fixed-size value per attempt.
fn revision(candidate: &Candidate) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    candidate.hash(&mut hash);
    hash.finish()
}

#[derive(Clone, Default)]
struct RetryOrder(VecDeque<u64>);

impl RetryOrder {
    fn defer(&mut self, candidate: &Candidate) {
        let id = revision(candidate);
        if let Some(index) = self.0.iter().position(|old| *old == id) {
            self.0.remove(index);
        }
        if self.0.len() == MAX_DEFERRED {
            self.0.pop_front();
        }
        self.0.push_back(id);
    }

    fn order<T>(&self, candidates: &mut [T], file: impl Fn(&T) -> &Candidate) {
        if self.0.is_empty() {
            return;
        }
        let last: HashMap<_, _> = self.0.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        if last.len() == MAX_DEFERRED
            && let Some(last) = self.0.back()
            && let Some(index) = candidates.iter().position(|c| revision(file(c)) == *last)
        {
            candidates.rotate_left(index + 1);
        }
        candidates.sort_by_cached_key(|c| last.get(&revision(file(c))).copied());
    }
}

/// Keep progress independently for each project still on disk.
type RetryHistory = HashMap<String, RetryOrder>;

/// Remember missing folders before the first usable one. Any of them can
/// return without the transcript changing.
#[derive(Default)]
struct HeadFolder {
    usable: Option<PathBuf>,
    missing: Vec<PathBuf>,
    missing_bytes: usize,
}

impl HeadFolder {
    fn observe(&mut self, value: &str) {
        let path = Path::new(value);
        if self.usable.is_some() || self.missing.iter().any(|p| p == path) {
            return;
        }
        if path.is_dir() {
            self.usable = Some(path.to_owned());
        } else if self.missing_bytes <= cache::MAX_ENTRY_BYTES {
            // Once too large to cache, don't retain any more paths.
            self.missing_bytes += size_of::<PathBuf>() + value.len();
            self.missing.push(path.to_owned());
        }
    }

    fn unavailable(&self) -> bool {
        self.usable.is_none() && !self.missing.is_empty()
    }

    fn finish(self) -> Result<(PathBuf, Vec<PathBuf>), SkipReason> {
        let cwd = self
            .usable
            .or_else(|| self.missing.first().cloned())
            .ok_or(SkipReason::NoWorkingDirectory)?;
        Ok((cwd, self.missing))
    }
}

/// What a cheap head read of a transcript tells us before parsing it.
#[derive(Clone, Debug)]
pub(crate) struct Peek {
    /// Working directory the conversation ran in.
    pub cwd: PathBuf,
    missing: Vec<PathBuf>,
    /// Harness-native session id, when the record names one.
    ///
    /// A harness that names a transcript by its file falls back to the file
    /// stem here, so a scan always has a provisional identity to group by.
    pub session_id: Option<String>,
    /// Whether a record in the head itself named the session id.
    ///
    /// The file-name fallback is not the conversation's own name: a late id
    /// found by the full parse still has to be recognised by path, while an
    /// explicit id at a path is a claim about that conversation.
    pub named_session: bool,
    /// Whether the head already showed a visible message.
    ///
    /// A rollout that only wrote setup metadata is not a conversation and must
    /// not use up a project's import quota.
    pub has_visible: bool,
    /// The first line of the first request in the head, to tell conversations
    /// apart before one is parsed.
    pub first_prompt: Option<String>,
}

/// Why one conversation was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkipReason {
    /// The file could not be opened or read.
    Unreadable,
    MissingDecoder,
    BadStream,
    ByteLimit,
    /// No record named a working directory.
    NoWorkingDirectory,
    DifferentProject,
    DifferentSession,
    UnresolvedFolder,
    /// The conversation has no visible message.
    Empty,
    /// Claude only ran commands and no model reply followed.
    OnlyCommands,
    /// The file holds more records than one import may read.
    TooManyRecords,
    /// The kept text needs more than [`MAX_KEPT_BYTES`].
    TooMuchText,
}

impl SkipReason {
    fn is_notable(self) -> bool {
        !matches!(self, Self::Empty | Self::OnlyCommands)
    }

    fn message(self) -> &'static str {
        match self {
            Self::MissingDecoder => {
                "Reading compressed Codex history requires zstd on this computer."
            }
            Self::BadStream => "a compressed Codex transcript could not be decoded",
            Self::ByteLimit => "a transcript exceeded the 4 GiB file or project limit",
            Self::Unreadable => "a transcript could not be read",
            Self::UnresolvedFolder => "a conversation’s working folder could not be resolved",
            Self::DifferentSession => "a transcript changed sessions after discovery",
            Self::DifferentProject => "a conversation did not belong to the selected project",
            Self::NoWorkingDirectory => "a transcript named no working folder",
            Self::Empty => "an empty conversation was skipped",
            Self::OnlyCommands => "a conversation with only commands was skipped",
            Self::TooManyRecords => {
                "a transcript exceeded 100,000 message records or 1,000,000 lines"
            }
            Self::TooMuchText => {
                "a conversation needed more text than an import keeps (32 MiB kept, 48 MiB per record)"
            }
        }
    }
}

/// Why one conversation could not become a thread.
enum ImportFailure {
    /// The transcript has nothing importable.
    Skipped(SkipReason),
    /// The transcript parsed but the thread could not be created.
    Failed,
}

/// One message kept from a transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeptMessage {
    pub role: MessageRole,
    pub text: String,
    pub at: DateTime<Utc>,
}

/// A fully parsed conversation ready to become a thread.
#[derive(Clone, Debug)]
pub(crate) struct ParsedConversation {
    pub source: ImportSource,
    pub path: PathBuf,
    pub cwd: PathBuf,
    skipped_folder: bool,
    pub session_id: Option<String>,
    pub title: String,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_active: DateTime<Utc>,
    pub messages: Vec<KeptMessage>,
    gaps: Vec<Gap>,
}

/// Positions in the original visible conversation, numbered from one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Gap {
    before: usize,
    start: usize,
    end: usize,
    total: usize,
}

impl Gap {
    fn notice(&self) -> String {
        if self.start == self.end {
            format!("Import skipped message {} of {}.", self.start, self.total)
        } else {
            format!(
                "Import skipped messages {}–{} of {}.",
                self.start, self.end, self.total
            )
        }
    }
}

/// The kept window while a transcript is streamed.
///
/// The journal keeps what the transcript said; the handoff applies its own
/// byte ceiling when the person writes again. Only the hard 32 MiB kept-text
/// limit is enforced here, so a long first prompt is stored whole.
pub(crate) struct History {
    first_user: Option<KeptMessage>,
    first_position: Option<usize>,
    total: usize,
    tail: VecDeque<KeptMessage>,
    /// Bytes of text in `tail`, so the limit is checked as the window grows.
    retained_bytes: usize,
    /// Set when more text was seen than one conversation may keep.
    overflow: bool,
    /// When the first message kept was written.
    first_at: Option<DateTime<Utc>>,
}

impl History {
    pub(crate) fn new() -> Self {
        Self {
            first_user: None,
            first_position: None,
            total: 0,
            tail: VecDeque::new(),
            retained_bytes: 0,
            overflow: false,
            first_at: None,
        }
    }

    /// Adds one visible message, keeping the first request and the newest rest.
    ///
    /// Once the limit is crossed nothing more is retained: the kept window is
    /// released and later messages are ignored, so one oversized conversation
    /// cannot grow memory toward the size of its file.
    pub(crate) fn push(&mut self, message: KeptMessage) {
        let request = message.role == MessageRole::User;
        self.push_message(message, request);
    }

    /// Some user-role messages are commands or setup, not requests.
    fn push_message(&mut self, message: KeptMessage, request: bool) {
        if self.overflow {
            return;
        }
        self.total += 1;
        if self.first_at.is_none() {
            self.first_at = Some(message.at);
        }
        if request && self.first_user.is_none() {
            self.first_position = Some(self.total);
            self.first_user = Some(message.clone());
        }
        self.retained_bytes = self.retained_bytes.saturating_add(message_cost(&message));
        self.tail.push_back(message);
        while self.tail.len() > MAX_KEPT_MESSAGES {
            if let Some(dropped) = self.tail.pop_front() {
                self.retained_bytes = self.retained_bytes.saturating_sub(message_cost(&dropped));
            }
        }
        if self.retained_bytes > MAX_KEPT_BYTES {
            self.note_overflow();
        }
    }

    /// Marks the conversation as one that cannot be kept whole.
    ///
    /// Used when the pending window or a single message outgrows the kept-text
    /// limit, so the importer skips it with a warning instead of dropping text.
    /// The text kept so far is released at once: the conversation is skipped,
    /// so holding it would only grow memory.
    pub(crate) fn note_overflow(&mut self) {
        self.overflow = true;
        self.first_user = None;
        self.tail.clear();
        self.retained_bytes = 0;
    }

    /// Bytes this window still holds, for a bounded-memory test.
    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// Messages this window still holds, for a bounded-memory test.
    #[cfg(test)]
    pub(crate) fn retained_len(&self) -> usize {
        self.tail.len()
    }

    /// When the first message kept was written, whether user or assistant.
    pub(crate) fn first_at(&self) -> Option<DateTime<Utc>> {
        self.first_at
    }

    /// The first user request's text, when one was kept.
    pub(crate) fn first_text(&self) -> Option<String> {
        self.first_user.as_ref().map(|message| message.text.clone())
    }

    /// Pin the first request by its position, even when another request
    /// has identical text and timestamp.
    fn pinned(&self) -> Option<usize> {
        self.first_position
            .filter(|pos| *pos <= self.total.saturating_sub(MAX_KEPT_MESSAGES))
    }

    fn gaps(&self) -> Vec<Gap> {
        let omitted = self.total.saturating_sub(MAX_KEPT_MESSAGES);
        let mut gaps = Vec::new();
        if let Some(position) = self.pinned() {
            if position > 1 {
                gaps.push(Gap {
                    before: 0,
                    start: 1,
                    end: position - 1,
                    total: self.total,
                });
            }
            gaps.push(Gap {
                before: 1,
                start: position + 1,
                end: omitted + 1,
                total: self.total,
            });
        } else if omitted > 0 {
            gaps.push(Gap {
                before: 0,
                start: 1,
                end: omitted,
                total: self.total,
            });
        }
        gaps
    }

    /// The final kept messages in order, capped at the import ceiling.
    pub(crate) fn finish(mut self) -> Result<Vec<KeptMessage>, SkipReason> {
        if self.overflow {
            return Err(SkipReason::TooMuchText);
        }
        let mut messages: Vec<KeptMessage> = self.tail.drain(..).collect();
        if self.pinned().is_some()
            && let Some(first) = self.first_user.take()
        {
            messages.insert(0, first);
        }
        // Keep the first request plus the newest 199.
        while messages.len() > MAX_KEPT_MESSAGES {
            messages.remove(1);
        }
        let bytes: usize = messages.iter().map(message_cost).sum();
        if bytes > MAX_KEPT_BYTES {
            return Err(SkipReason::TooMuchText);
        }
        Ok(messages)
    }
}

fn message_cost(message: &KeptMessage) -> usize {
    message.text.len().saturating_add(16)
}

/// Keep the ellipsis inside the title's UTF-8 byte limit.
fn shorten_title(mut text: String) -> String {
    const LIMIT: usize = 100;
    if text.len() <= LIMIT {
        return text;
    }
    let mut cut = LIMIT - '…'.len_utf8();
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push('…');
    text.shrink_to_fit();
    text
}

/// The first line of a request, used when the source saved no title.
pub(crate) fn derive_title(text: &str) -> String {
    let text = strip_wake_envelope(text);
    let line = text.trim().split('\n').next().unwrap_or_default();
    shorten_title(line.trim().to_owned())
}

fn strip_wake_envelope(text: &str) -> &str {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<wake")
        && let Some(close) = rest.find('>')
    {
        let inner = &rest[close + 1..];
        return inner
            .split_once("</wake>")
            .map(|(body, _)| body)
            .unwrap_or(inner);
    }
    text
}

/// Parses an RFC 3339 timestamp from either format.
pub(crate) fn parse_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    let text = value?.trim();
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

/// Finds the git checkout a folder belongs to, including linked worktrees.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Checkout {
    git: bool,
    path: PathBuf,
    name: String,
}

fn checkout(cwd: &Path) -> Result<Checkout, SkipReason> {
    let path = std::fs::canonicalize(cwd).map_err(|_| SkipReason::UnresolvedFolder)?;
    if !path.is_dir() {
        return Err(SkipReason::UnresolvedFolder);
    }
    Ok(git_group(&path).unwrap_or_else(|| Checkout {
        git: false,
        name: folder_name(&path),
        path,
    }))
}

fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn git_group(start: &Path) -> Option<Checkout> {
    let root = find_git_root(start)?;
    let dot_git = root.join(".git");
    let (config, main) = if dot_git.is_dir() {
        (dot_git.join("config"), root.clone())
    } else {
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        let target = pointer
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:").map(str::trim))?;
        let git_dir = resolve_path(&root, target);
        let git_dir = std::fs::canonicalize(&git_dir).unwrap_or(git_dir);
        if git_dir
            .components()
            .any(|component| component.as_os_str() == "worktrees")
        {
            let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
            let common_dir = resolve_path(&git_dir, common.trim());
            let common_dir = std::fs::canonicalize(&common_dir).unwrap_or(common_dir);
            let main = if common_dir.file_name().is_some_and(|name| name == ".git") {
                common_dir
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| root.clone())
            } else {
                root.clone()
            };
            (common_dir.join("config"), main)
        } else {
            (git_dir.join("config"), root.clone())
        }
    };
    let remote = read_origin_url(&config);
    let name = remote
        .as_deref()
        .and_then(github_repository)
        .unwrap_or_else(|| folder_name(&main));
    Some(Checkout {
        git: true,
        path: main,
        name,
    })
}

fn resolve_path(base: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The `origin` URL from a git config file.
fn read_origin_url(config: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_origin = line.replace(' ', "") == "[remote\"origin\"]";
            continue;
        }
        if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

/// `owner/name` for a GitHub remote URL, or `None` for any other host.
pub(crate) fn github_repository(url: &str) -> Option<String> {
    let url = url.trim();
    let index = url.find("github.com")?;
    let rest = &url[index + "github.com".len()..];
    let rest = rest.trim_start_matches(['/', ':']);
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/').filter(|part| !part.is_empty());
    let owner = parts.next()?;
    let name = parts.next()?;
    if owner == ".." || name == ".." {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// Resolves a path the same way on every platform.
///
/// Windows may report a path with its extended-length prefix (`\\?\C:\…`,
/// `\\?\UNC\server\share\…`); the prefix describes spelling, not a different
/// place, so it is stripped before comparing. The rest is canonicalised when
/// it exists, following a symlinked `~/Downloads` to its real folder.
fn normalise_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let plain = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    };
    std::fs::canonicalize(&plain).unwrap_or(plain)
}

fn is_under_downloads(path: &Path, home: &Path) -> bool {
    let downloads = normalise_path(&home.join("Downloads"));
    let path = normalise_path(path);
    path.starts_with(&downloads)
}

/// Bytes of a transcript hashed when it names no session id.
const FINGERPRINT_BYTES: usize = 64 * 1024;

/// A stable identity for a transcript that names no session.
///
/// The path alone is not enough: a truncated or rewritten transcript is a new
/// conversation and must be importable. The size and a hash of the head make
/// the identity change when the content does.
fn content_fingerprint(path: &Path, size: u64) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());
    if let Ok(mut file) = File::open(path) {
        let mut buffer = vec![0u8; FINGERPRINT_BYTES];
        if let Ok(read) = std::io::Read::read(&mut file, &mut buffer) {
            hasher.update(&buffer[..read]);
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// The source identity the journal stores for one transcript.
fn imported_key(source: ImportSource, session_id: Option<&str>, path: &Path, size: u64) -> String {
    let path = path.display().to_string();
    match session_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => rein_protocol::source_key(source, Some(id), &path),
        None => rein_protocol::path_source_key(
            source,
            &path,
            size,
            &content_fingerprint(Path::new(&path), size),
        ),
    }
}

/// The remote names the project. Only the canonical checkout identifies it.
#[derive(Clone, Debug)]
struct ProjectLocation {
    root: PathBuf,
}

impl ProjectLocation {
    /// Check the working folder and return its sidebar grouping, if different.
    fn verify(&self, cwd: &Path, home: &Path) -> Result<Option<String>, SkipReason> {
        let root = checkout(cwd)?.path;
        if root != self.root || is_under_downloads(cwd, home) {
            return Err(SkipReason::DifferentProject);
        }
        Ok((cwd.as_os_str() != root.as_os_str()).then(|| root.display().to_string()))
    }
}

const FOLDER_WARNING: &str = "A working folder could not be resolved. Its messages are kept, but rein could not verify that they belonged to the same project.";

/// Keep the last usable working folder. A removed directory cannot
/// establish a new project or erase evidence of an earlier checkout.
struct WorkingFolder {
    downloads: PathBuf,
    current: Option<PathBuf>,
    // Once established, a checkout remains evidence even if a later
    // visit finds its working directory gone.
    verified_root: Option<Checkout>,
    skipped: bool,
    // Adjacent records often repeat the same unavailable path or plain subfolder.
    ignored: Option<PathBuf>,
}

impl WorkingFolder {
    fn new(home: &Path) -> Self {
        Self {
            downloads: normalise_path(&home.join("Downloads")),
            current: None,
            verified_root: None,
            skipped: false,
            ignored: None,
        }
    }

    fn observe(&mut self, value: &str) -> Result<(), SkipReason> {
        let next = Path::new(value);
        if self.ignored.as_deref() == Some(next) {
            return Ok(());
        }
        self.ignored = None;
        if self.current.as_deref() == Some(next) {
            return Ok(());
        }
        // A visit can be excluded even when it leaves the workspace
        // unchanged, for example from home into Downloads.
        if normalise_path(next).starts_with(&self.downloads) {
            return Err(SkipReason::DifferentProject);
        }
        if let Some(previous) = self.current.as_deref() {
            let Ok(folder) = checkout(next) else {
                self.skipped = true;
                self.ignored = Some(next.to_owned());
                return Ok(());
            };
            if self.verified_root.is_none() {
                self.verified_root = Some(match checkout(previous) {
                    Ok(old) => old,
                    // A rewind can start with records from a deleted folder.
                    Err(SkipReason::UnresolvedFolder) => {
                        self.skipped = true;
                        folder.clone()
                    }
                    Err(error) => return Err(error),
                });
            }
            let root = self.verified_root.as_ref().expect("established above");
            if root.path != folder.path {
                // A plain folder has no Git root to group its children.
                // Keep its original workspace, even across sibling visits.
                if !root.git && !folder.git && folder.path.starts_with(&root.path) {
                    self.ignored = Some(next.to_owned());
                    return Ok(());
                }
                return Err(SkipReason::DifferentProject);
            }
        }
        self.current = Some(next.to_owned());
        Ok(())
    }
}

/// One accepted transcript in a project group.
#[derive(Clone, Debug)]
struct ConversationFile {
    identity: Option<blake3::Hash>,
    candidate: Candidate,
    already_imported: bool,
    codex_names: Option<Arc<names::CodexNames>>,
    project: ProjectLocation,
}

/// A project group while scanning.
struct Group {
    key: String,
    path: PathBuf,
    name: String,
    git: bool,
    last_active: DateTime<Utc>,
    files: Vec<ConversationFile>,
    bytes: u64,
    attempts: u32,
    limited_count: bool,
    limited_bytes: bool,
}

/// Whether the per-project limits still have room for one conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Accepted,
    TooMany,
    TooLarge,
}

impl Group {
    fn offer(&mut self, size: u64, warnings: &mut Vec<String>) -> bool {
        match self.admit(size) {
            Admission::Accepted => return true,
            Admission::TooMany if !self.limited_count => {
                self.limited_count = true;
                warnings.push(format!(
                    "{} has more than {MAX_CONVERSATIONS_PER_PROJECT} conversations; only one batch is offered.",
                    self.name
                ));
            }
            Admission::TooLarge if !self.limited_bytes => {
                self.limited_bytes = true;
                warnings.push(format!(
                    "{} holds more than 4 GiB of transcripts; only one batch is offered.",
                    self.name
                ));
            }
            _ => {}
        }
        false
    }

    /// Counts one not-yet-imported transcript against the per-project limits.
    fn admit(&mut self, size: u64) -> Admission {
        if self.attempts >= MAX_CONVERSATIONS_PER_PROJECT {
            return Admission::TooMany;
        }
        if self.bytes.saturating_add(size) > MAX_PROJECT_BYTES {
            return Admission::TooLarge;
        }
        self.attempts += 1;
        self.bytes = self.bytes.saturating_add(size);
        Admission::Accepted
    }
}

/// The outcome of one scan with the per-conversation data the importer needs.
struct ScanOutcome {
    scan: ImportScan,
    groups: BTreeMap<String, Group>,
    /// Transcript heads read, so a test can prove the scan stops early.
    #[cfg(test)]
    peeks: u64,
}

/// Imports saved conversations into real threads.
pub struct ImportService {
    journal: Arc<dyn Journal>,
    projects: Arc<ProjectService>,
    threads: Arc<ThreadManager>,
    host: HostId,
    home: PathBuf,
    claude_home: PathBuf,
    codex_home: PathBuf,
    /// Overrides that could not be resolved, shown with the first scan.
    home_warnings: Vec<String>,
    events: broadcast::Sender<ImportEvent>,
    state: Arc<Mutex<ImportState>>,
    /// Held while one conversation is imported on its own, so a repeated call
    /// waits for the first and finds its thread instead of parsing again.
    single: Mutex<()>,
    /// Full scans can be long. Keep their threads off the shared blocking
    /// pool and bound them even if a mount stops answering.
    scans: Arc<tokio::sync::Semaphore>,
    cache: cache::HeadCache,
}

struct ImportState {
    retry_last: Arc<RetryHistory>,
    progress: Option<ImportProgress>,
    running: bool,
}

impl ImportService {
    pub(crate) fn importing(&self) -> bool {
        self.single.try_lock().is_err() || self.state.try_lock().map_or(true, |state| state.running)
    }

    /// Opens the service, resolving each harness's configured home.
    pub fn open(
        journal: Arc<dyn Journal>,
        projects: Arc<ProjectService>,
        threads: Arc<ThreadManager>,
        host: HostId,
        home: PathBuf,
    ) -> Self {
        let mut home_warnings = Vec::new();
        let mut resolved = |kind| {
            let default = home.join(match kind {
                rein_protocol::HarnessKind::Codex => ".codex",
                _ => ".claude",
            });
            match rein_harness::harness_home(kind, &home) {
                Ok(Some(path)) => path,
                Ok(None) => default,
                Err(error) => {
                    home_warnings.push(format!("{error}. Reading {} instead.", default.display()));
                    default
                }
            }
        };
        let claude_home = resolved(rein_protocol::HarnessKind::ClaudeCode);
        let codex_home = resolved(rein_protocol::HarnessKind::Codex);
        let mut service = Self::with_homes(
            journal,
            projects,
            threads,
            host,
            home,
            claude_home,
            codex_home,
        );
        service.home_warnings = home_warnings;
        service
    }

    /// Like [`Self::open`] with explicit harness homes (tests).
    pub fn with_homes(
        journal: Arc<dyn Journal>,
        projects: Arc<ProjectService>,
        threads: Arc<ThreadManager>,
        host: HostId,
        home: PathBuf,
        claude_home: PathBuf,
        codex_home: PathBuf,
    ) -> Self {
        Self {
            journal,
            projects,
            threads,
            host,
            home,
            claude_home,
            codex_home,
            home_warnings: Vec::new(),
            events: broadcast::channel(64).0,
            state: Arc::new(Mutex::new(ImportState {
                progress: None,
                running: false,
                retry_last: Arc::default(),
            })),
            single: Mutex::new(()),
            scans: Arc::new(tokio::sync::Semaphore::new(2)),
            cache: cache::HeadCache::default(),
        }
    }

    /// The folder a harness keeps its conversations in on this computer, as
    /// the import reads it: where a subagent's transcript is looked up too
    /// (ADR-156).
    pub fn harness_home(&self, kind: rein_protocol::HarnessKind) -> Option<&std::path::Path> {
        match kind {
            rein_protocol::HarnessKind::ClaudeCode => Some(&self.claude_home),
            rein_protocol::HarnessKind::Codex => Some(&self.codex_home),
            _ => None,
        }
    }

    /// Progress frames for connected clients.
    pub fn subscribe(&self) -> broadcast::Receiver<ImportEvent> {
        self.events.subscribe()
    }

    /// The current or most recent run.
    pub async fn status(&self) -> Option<ImportProgress> {
        self.state.lock().await.progress.clone()
    }

    /// Finds importable conversations without changing anything.
    pub async fn scan(&self) -> ImportScan {
        self.scan_outcome().await.scan
    }

    async fn scan_outcome(&self) -> ScanOutcome {
        let slot = self
            .scans
            .clone()
            .acquire_owned()
            .await
            .expect("never closed");
        let imported = match self.journal.list_imported_sources().await {
            Ok(records) => ImportedSources::from_records(records),
            Err(error) => {
                tracing::warn!(%error, "could not read the imported-source list");
                ImportedSources::default()
            }
        };
        let imported = ImportedSources {
            owned: owned_keys(self.journal.as_ref()).await,
            retry_last: Arc::clone(&self.state.lock().await.retry_last),
            ..imported
        };
        let registered = self.projects.list().await;
        let home = self.home.clone();
        let claude_home = self.claude_home.clone();
        let codex_home = self.codex_home.clone();
        let home_warnings = self.home_warnings.clone();
        let heads = Heads {
            cache: self.cache.clone(),
            ..Heads::default()
        };
        let _stop = StopOnDrop(heads.cancel.clone());
        let (send, receive) = tokio::sync::oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("rein-import-scan".into())
            .spawn(move || {
                let _slot = slot;
                let registered = registered
                    .into_iter()
                    .take_while(|_| !heads.cancel.is_cancelled())
                    .map(|project| canonical(&project.path))
                    .collect();
                if !heads.cancel.is_cancelled() {
                    let _ = send.send(scan_blocking(
                        &home,
                        &claude_home,
                        &codex_home,
                        &imported,
                        &registered,
                        heads,
                    ));
                }
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "could not start an import scan");
        }
        match receive.await {
            Ok(mut outcome) => {
                outcome.scan.warnings.splice(0..0, home_warnings);
                outcome
            }
            Err(error) => {
                tracing::error!(%error, "the import scan worker did not finish");
                ScanOutcome {
                    scan: ImportScan {
                        projects: Vec::new(),
                        warnings: vec!["The import scan could not finish.".to_owned()],
                        scanned_at: Utc::now(),
                    },
                    groups: BTreeMap::new(),
                    #[cfg(test)]
                    peeks: 0,
                }
            }
        }
    }

    /// Starts importing every not-yet-imported conversation in `project_keys`.
    ///
    /// Returns as soon as the run is claimed; progress is broadcast. A second
    /// start while one runs is refused. `submission_id` is the client's id for
    /// this start; the run carries it in every progress report.
    pub async fn start(
        &self,
        project_keys: Vec<String>,
        submission_id: Option<String>,
    ) -> Result<ImportProgress, ProtoError> {
        self.start_checked(project_keys, submission_id, || Ok(()))
            .await
    }

    /// Recheck a remote caller's grant after discovery, just before the
    /// run becomes visible and continues independently of its connection.
    pub(crate) async fn start_checked(
        &self,
        project_keys: Vec<String>,
        submission_id: Option<String>,
        check: impl FnOnce() -> Result<(), ProtoError>,
    ) -> Result<ImportProgress, ProtoError> {
        if project_keys.is_empty() {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "Choose at least one project to import.",
                "Select the projects whose conversations you want.",
            ));
        }
        {
            let state = self.state.lock().await;
            if state.running {
                return Err(ProtoError::new(
                    ProtoErrorCode::Conflict,
                    "an import is already running",
                    "Wait for it to finish, then start another.",
                ));
            }
        }
        let outcome = self.scan_outcome().await;
        let wanted: HashSet<&str> = project_keys.iter().map(String::as_str).collect();
        let available: HashSet<_> = outcome.groups.keys().cloned().collect();
        let selected: Vec<Group> = outcome
            .groups
            .into_values()
            .filter(|group| wanted.contains(group.key.as_str()))
            .collect();
        if selected.is_empty() {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                "No conversations were found for the selected projects.",
                "Scan again; the transcripts may have been removed.",
            ));
        }
        let conversations_total = selected
            .iter()
            .map(|group| group.files.len() as u32)
            .sum::<u32>();
        let import_id = format!("imp_{}", uuid::Uuid::now_v7().simple());
        let progress = ImportProgress::starting(
            import_id,
            selected.len() as u32,
            conversations_total,
            submission_id,
        );
        {
            let mut state = self.state.lock().await;
            if state.running {
                return Err(ProtoError::new(
                    ProtoErrorCode::Conflict,
                    "an import is already running",
                    "Wait for it to finish, then start another.",
                ));
            }
            check()?;
            Arc::make_mut(&mut state.retry_last).retain(|key, _| available.contains(key));
            state.running = true;
            state.progress = Some(progress.clone());
        }
        let _ = self.events.send(ImportEvent {
            progress: progress.clone(),
        });
        let service = ImportRunner {
            journal: Arc::clone(&self.journal),
            cache: self.cache.clone(),
            projects: Arc::clone(&self.projects),
            threads: Arc::clone(&self.threads),
            host: self.host.clone(),
            home: self.home.clone(),
            events: self.events.clone(),
            warnings: outcome.scan.warnings,
            state: Arc::clone(&self.state),
        };
        let worker_progress = progress.clone();
        tokio::spawn(async move {
            service.run(selected, worker_progress).await;
        });
        Ok(progress)
    }
}

/// The source keys of the conversations rein's threads run.
async fn owned_keys(journal: &dyn Journal) -> HashSet<String> {
    match journal.owned_sessions().await {
        Ok(sessions) => session::owned_keys(sessions),
        Err(error) => {
            tracing::warn!(%error, "could not read which conversations rein runs");
            HashSet::new()
        }
    }
}

/// The work of one import run.
struct ImportRunner {
    journal: Arc<dyn Journal>,
    cache: cache::HeadCache,
    projects: Arc<ProjectService>,
    threads: Arc<ThreadManager>,
    host: HostId,
    /// The user's home, so a transcript that moved into `~/Downloads` is not
    /// imported even when its head named another folder.
    home: PathBuf,
    events: broadcast::Sender<ImportEvent>,
    warnings: Vec<String>,
    /// The run's state, so every published snapshot is what a reopened dialog
    /// reads.
    state: Arc<Mutex<ImportState>>,
}

impl ImportRunner {
    async fn run(self, groups: Vec<Group>, progress: ImportProgress) {
        let mut progress = progress;
        let mut retry_last = Arc::clone(&self.state.lock().await.retry_last);
        progress.warnings.extend(self.warnings.iter().cloned());
        // Every progress update copies its warnings. Report a repeated
        // failure once from the start, while counting each skipped file.
        let mut reported: HashSet<_> = self.warnings.iter().map(String::as_str).collect();
        let registered = self
            .projects
            .list()
            .await
            .into_iter()
            .map(|project| project.path)
            .collect::<HashSet<_>>();
        for group in groups {
            progress.current_project = Some(group.name.clone());
            self.publish(&progress).await;
            let mut remaining = MAX_PROJECT_BYTES;
            let mut failed = false;
            let root = group.path.display().to_string();
            let mut created = false;
            let mut saved = registered.contains(&root);
            for file in group.files {
                if file.already_imported {
                    progress.conversations_done += 1;
                    progress.skipped += 1;
                    self.publish(&progress).await;
                    continue;
                }
                let before = remaining;
                let result = if before == 0 {
                    Err(ImportFailure::Skipped(SkipReason::ByteLimit))
                } else {
                    self.import_one(&file, &mut remaining).await
                };
                // A usable head can hide a bad tail or a late owned id. A
                // retry still reads at most one batch, but these revisions
                // no longer fill it ahead of files we have never tried.
                if !matches!(result, Ok(Imported::Created(_)))
                    && (remaining > 0 || before == MAX_PROJECT_BYTES)
                {
                    failed = true;
                    Arc::make_mut(&mut retry_last)
                        .entry(group.key.clone())
                        .or_default()
                        .defer(&file.candidate);
                }
                progress.conversations_done += 1;
                match result {
                    Ok(Imported::Created(warning)) => {
                        if let Some(message) = warning
                            && reported.insert(message)
                        {
                            progress.warnings.push(message.to_owned());
                        }
                        progress.imported += 1;
                        if !created && !saved {
                            if let Some(warning) =
                                add_project(&self.projects, root.clone(), &group.name).await
                            {
                                progress.warnings.push(warning);
                            } else {
                                saved = true;
                            }
                        }
                        created = true;
                    }
                    Ok(Imported::AlreadyClaimed) => progress.skipped += 1,
                    Ok(Imported::Nothing) => progress.skipped += 1,
                    Err(ImportFailure::Skipped(reason)) => {
                        progress.skipped += 1;
                        if reason.is_notable() && reported.insert(reason.message()) {
                            progress.warnings.push(reason.message().to_owned());
                        }
                    }
                    Err(ImportFailure::Failed) => {
                        progress.failed += 1;
                        let message = "A conversation could not be turned into a thread.";
                        if reported.insert(message) {
                            progress.warnings.push(message.to_owned());
                        }
                    }
                }
                self.publish(&progress).await;
            }
            if created && saved {
                registration::finished(self.journal.as_ref(), &root).await;
            }
            if !failed && !group.limited_count && !group.limited_bytes {
                Arc::make_mut(&mut retry_last).remove(&group.key);
            }
            progress.projects_done += 1;
            self.publish(&progress).await;
        }
        self.state.lock().await.retry_last = retry_last;
        progress.running = false;
        progress.current_project = None;
        progress.finished_at = Some(Utc::now());
        progress.warnings.sort();
        progress.warnings.dedup();
        self.publish(&progress).await;
    }

    /// Parses and creates one thread.
    async fn import_one(
        &self,
        file: &ConversationFile,
        remaining: &mut u64,
    ) -> Result<Imported, ImportFailure> {
        let Some((request, warning)) =
            prepare(file, &self.host, &self.home, remaining, &self.cache).await?
        else {
            return Ok(Imported::Nothing);
        };
        // The journal checks the parsed session under the claim's write lock.
        self.threads
            .import_thread(request)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "could not create an imported thread");
                ImportFailure::Failed
            })
            .map(|created| {
                if created {
                    Imported::Created(warning)
                } else {
                    Imported::AlreadyClaimed
                }
            })
    }

    /// Publishes one progress snapshot and keeps it for a reopening dialog.
    async fn publish(&self, progress: &ImportProgress) {
        {
            let mut state = self.state.lock().await;
            state.progress = Some(progress.clone());
            if !progress.running {
                state.running = false;
            }
        }
        let _ = self.events.send(ImportEvent {
            progress: progress.clone(),
        });
    }
}

/// Adds a project an import found, or says why it could not.
async fn add_project(projects: &ProjectService, path: String, name: &str) -> Option<String> {
    projects
        .add(
            rein_protocol::ProjectSource::Existing { path },
            Some(name.to_owned()),
        )
        .await
        .err()
        .map(|error| format!("Could not add {name}: {}", error.message))
}

type Prepared = (NewImportedThread, Option<&'static str>);

/// Parses one transcript into the thread it becomes, with every check an
/// import makes. `None` when it has nothing importable.
async fn prepare(
    file: &ConversationFile,
    host: &HostId,
    home: &Path,
    remaining: &mut u64,
    cache: &cache::HeadCache,
) -> Result<Option<Prepared>, ImportFailure> {
    let result = prepare_thread(file, host, home, remaining).await;
    // A replacement can have the cached size and timestamp, even if it
    // now fails before supplying a session id or an identifiable checkout.
    if !matches!(result, Ok(Some(_))) {
        cache.forget(&file.candidate);
    }
    result
}

async fn prepare_thread(
    file: &ConversationFile,
    host: &HostId,
    home: &Path,
    remaining: &mut u64,
) -> Result<Option<Prepared>, ImportFailure> {
    // Parsing streams a whole transcript from disk. It runs off the async
    // runtime, the same way a discovery scan does, so a long conversation
    // cannot hold a worker thread that other requests need.
    let path = file.candidate.path.clone();
    let source = file.candidate.source;
    let parsed = parse_off_runtime(source, path, remaining, file.codex_names.clone(), home).await?;
    // A replacement file may name a different checkout than discovery did.
    let cwd = parsed.cwd.clone();
    let home = home.to_path_buf();
    let project = file.project.clone();
    let project_path = tokio::task::spawn_blocking(move || project.verify(&cwd, &home))
        .await
        .map_err(|_| ImportFailure::Failed)?
        .map_err(ImportFailure::Skipped)?;
    let title = rein_forge::redact(parsed.title.trim());
    let mut messages = parsed
        .messages
        .iter()
        .map(|message| ImportedThreadMessage {
            role: message.role,
            text: rein_forge::redact(&message.text),
            at: message.at,
        })
        .collect::<Vec<_>>();
    if messages.is_empty() {
        return Ok(None);
    }
    // System notices survive a restart with the transcript. They are
    // excluded from search and from the journal history used for handoff.
    for gap in parsed.gaps.iter().rev() {
        messages.insert(
            gap.before,
            ImportedThreadMessage {
                role: MessageRole::System,
                at: messages[gap.before].at,
                text: gap.notice(),
            },
        );
    }
    // Even a replacement with the same size and timestamp must not let
    // a cached preview select a different session. Check the full parse
    // before trying to claim it under the journal's write lock.
    let claim_key = imported_key(
        parsed.source,
        parsed.session_id.as_deref(),
        &file.candidate.path,
        file.candidate.size,
    );
    if file.identity != Some(blake3::hash(claim_key.as_bytes())) {
        return Err(ImportFailure::Skipped(SkipReason::DifferentSession));
    }
    let warning = parsed.skipped_folder.then_some(FOLDER_WARNING);
    Ok(Some((
        NewImportedThread {
            host: host.clone(),
            harness: file.candidate.source.harness(),
            workspace_path: parsed.cwd.display().to_string(),
            project_path,
            model: parsed.model.unwrap_or_default(),
            title: if title.trim().is_empty() {
                "Imported thread".to_owned()
            } else {
                title
            },
            created_at: parsed.created_at,
            last_active: parsed.last_active,
            resume_id: parsed.session_id,
            source: parsed.source,
            source_path: parsed.path.display().to_string(),
            source_key: claim_key,
            messages,
        },
        warning,
    )))
}

/// Dropping an async task does not stop its blocking reader. Check the
/// flag before each buffer refill and before opening another transcript.
struct StopOnDrop(Cancel);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Parses one transcript on the blocking pool.
///
/// The parsers use ordinary blocking file I/O. Running them inline would stall
/// the async worker for as long as the transcript takes to read, so a busy
/// daemon could not answer anything else meanwhile.
async fn parse_off_runtime(
    source: ImportSource,
    path: PathBuf,
    remaining: &mut u64,
    codex_names: Option<Arc<names::CodexNames>>,
    home: &Path,
) -> Result<ParsedConversation, ImportFailure> {
    let home = home.to_owned();
    let budget = Budget::new(*remaining);
    let _stop = StopOnDrop(budget.cancel.clone());
    let parsed = tokio::task::spawn_blocking(move || {
        let result = match source {
            ImportSource::ClaudeCode => claude::parse_with_budget(&path, &budget, &home),
            ImportSource::Codex => {
                codex::parse_with_budget(&path, &budget, &home).map(|mut parsed| {
                    if let Some(title) = codex_names
                        .as_ref()
                        .and_then(|names| names.get(parsed.session_id.as_deref()))
                    {
                        parsed.title = title.to_owned();
                    }
                    parsed
                })
            }
        };
        (result, budget.remaining.get())
    })
    .await;
    match parsed {
        Ok((result, left)) => {
            *remaining = left;
            result.map_err(ImportFailure::Skipped)
        }
        Err(error) => {
            tracing::warn!(%error, "a transcript parser did not finish");
            Err(ImportFailure::Failed)
        }
    }
}

/// What one conversation's import attempt did.
enum Imported {
    /// A new thread was written.
    Created(Option<&'static str>),
    /// Another run had already claimed the source.
    AlreadyClaimed,
    /// The transcript has nothing importable.
    Nothing,
}

fn canonical(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// The source conversations this daemon already imported.
#[derive(Default)]
pub(crate) struct ImportedSources {
    /// Ordering hints only. A changed file regains its normal priority.
    retry_last: Arc<RetryHistory>,
    /// Every claimed source key.
    keys: HashSet<String>,
    /// Every claim stored for each transcript path, oldest first.
    ///
    /// A path can hold several claims: a transcript that was rewritten and
    /// imported again, then restored to an earlier version, still matches the
    /// claim that pinned that version. A file's path is enough to recognise an
    /// already-imported source without reading its head again, which is what
    /// lets a full project stop early.
    by_path: HashMap<String, Vec<String>>,
    /// The thread each claimed source became.
    threads: HashMap<String, ThreadId>,
    /// The conversations rein's own threads run. Importing one would make a
    /// second thread write to it.
    owned: HashSet<String>,
}

impl ImportedSources {
    fn from_records(records: Vec<crate::journal::ImportedSourceRecord>) -> Self {
        let mut sources = Self::default();
        for record in records {
            sources
                .by_path
                .entry(record.path)
                .or_default()
                .push(record.key.clone());
            sources.threads.insert(record.key.clone(), record.thread_id);
            sources.keys.insert(record.key);
        }
        sources
    }

    fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    fn keys_for_path(&self, path: &Path) -> &[String] {
        self.by_path
            .get(path.to_string_lossy().as_ref())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The newest claim stored for this path that names its conversation, not
    /// its file version.
    ///
    /// Only a session-id claim is matched by path. A path-keyed claim pins the
    /// file's size and content fingerprint, so a transcript that kept growing
    /// is a new conversation and must be offered again, just as the scan did
    /// before it looked at paths at all.
    fn session_claim(&self, path: &Path) -> Option<&str> {
        self.keys_for_path(path)
            .iter()
            .rev()
            .map(String::as_str)
            .find(|key| !rein_protocol::path_keyed_source_key(key))
    }

    #[cfg(test)]
    fn contains_path(&self, path: &Path) -> bool {
        self.session_claim(path).is_some()
    }

    /// The claim that already imported this transcript, however it was named.
    ///
    /// `head_key` is only what the cheap peek could compute. A transcript whose
    /// session id appears later in the file was claimed under its full-parse
    /// key, which is the identity the journal stored against the path; a head
    /// that named no session of its own therefore falls back to the path claim.
    /// A head that did name one has spoken about the conversation itself, and
    /// the path claim only hides it when that claim is the same id: a
    /// different id at the same path is another conversation, such as a
    /// transcript that was replaced in place.
    fn claim<'a>(&'a self, path: &Path, head_key: &'a str, named_session: bool) -> Option<&'a str> {
        if self.contains(head_key) {
            Some(head_key)
        } else if named_session {
            None
        } else {
            self.session_claim(path)
        }
    }

    #[cfg(test)]
    fn contains_transcript(&self, path: &Path, head_key: &str, named_session: bool) -> bool {
        self.claim(path, head_key, named_session).is_some()
    }

    /// Whether a claim stored for this path already covers this exact file.
    ///
    /// Used when a project's quota is spent and no head is read. A claim that
    /// names the conversation still counts the transcript for its project. A
    /// path-keyed claim pins the file's size and content fingerprint, so a
    /// transcript that grew or was rewritten in place is a new conversation and
    /// is not counted as the imported file.
    ///
    /// Every claim for the path is checked, not only the newest: a transcript
    /// imported, rewritten and imported again, then restored to the version
    /// that was imported first, matches the older claim and counts.
    fn covers_file(&self, path: &Path, size: u64) -> bool {
        let keys = self.keys_for_path(path);
        if keys.is_empty() {
            return false;
        }
        if keys
            .iter()
            .any(|key| !rein_protocol::path_keyed_source_key(key))
        {
            return true;
        }
        let fingerprint = content_fingerprint(path, size);
        keys.iter().any(|key| {
            rein_protocol::path_keyed_source_size(key) == Some(size)
                && rein_protocol::path_keyed_source_fingerprint(key) == Some(fingerprint.as_str())
        })
    }
}

fn scan_blocking(
    home: &Path,
    claude_home: &Path,
    codex_home: &Path,
    imported: &ImportedSources,
    registered: &HashSet<PathBuf>,
    mut heads: Heads,
) -> ScanOutcome {
    let mut warnings = Vec::new();
    let candidates = discover_all(claude_home, codex_home, &mut warnings, &heads.cancel);
    let search_start = heads.cache.search_start(&candidates);
    let initial_spent = heads.search_spent;
    let mut resume = None;
    let codex_names = Arc::new(names::CodexNames::new(codex_home));
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    // Claude keeps one folder per working directory, so once a project's quota
    // is full its other transcripts are not read at all. The folder maps to the
    // group whose quota filled, so an already-imported transcript in it is
    // still recorded.
    let mut full_folders: HashMap<PathBuf, String> = HashMap::new();
    #[cfg(test)]
    let mut peeks = 0u64;
    for (index, candidate) in candidates.into_iter().enumerate() {
        if heads.cancel.is_cancelled() {
            break;
        }
        let folder = candidate
            .path
            .parent()
            .filter(|_| candidate.source == ImportSource::ClaudeCode)
            .map(Path::to_path_buf);
        if let Some(key) = folder.as_ref().and_then(|folder| full_folders.get(folder)) {
            // The quota is spent: no head is read. An already-imported source
            // still counts for its project, so older conversations are not
            // hidden behind it on a later attempt.
            if imported.covers_file(&candidate.path, candidate.size)
                && let Some(group) = groups.get_mut(key)
            {
                group.files.push(ConversationFile {
                    // Counted only. This file will never be parsed.
                    identity: None,
                    candidate,
                    already_imported: true,
                    codex_names: None,
                    project: ProjectLocation {
                        root: group.path.clone(),
                    },
                });
            }
            continue;
        }
        #[cfg(test)]
        {
            peeks += 1;
        }
        let before = heads.search_spent;
        let examined = examine(
            &candidate,
            home,
            imported,
            &mut heads,
            index >= search_start,
        );
        if before < FOLDER_SEARCH_BYTES && heads.search_spent == FOLDER_SEARCH_BYTES {
            // Give a partial file a full allowance next time. If it took
            // the entire allowance by itself, let older files go first.
            resume = Some((revision(&candidate), before == initial_spent));
        }
        let located = match examined {
            Examined::Located(located) => *located,
            Examined::Hidden | Examined::Commands | Examined::Deferred(_) => continue,
            Examined::Unusable(warning) => {
                warnings.push(warning);
                continue;
            }
        };
        // A conversation a rein thread runs already is not offered, and does not
        // take a place from one that is.
        if located.claim.is_none() && imported.owned.contains(&located.head_key) {
            continue;
        }
        if !located.peek.missing.is_empty() {
            warnings.push(FOLDER_WARNING.to_owned());
        }
        let already_imported = located.claim.is_some();
        let Located {
            key,
            path,
            name,
            git,
            ..
        } = located;
        let project = ProjectLocation { root: path.clone() };
        let group_key = key.clone();
        let group = groups.entry(key).or_insert_with(|| Group {
            key: group_key.clone(),
            path,
            name,
            git,
            last_active: candidate.mtime,
            files: Vec::new(),
            bytes: 0,
            attempts: 0,
            limited_count: false,
            limited_bytes: false,
        });
        group.last_active = group.last_active.max(candidate.mtime);
        // A source this daemon already imported costs nothing to read, so it
        // neither uses the quota nor hides an older conversation behind it.
        // A retry needs this project's own order before its quota is
        // spent. Only retain the candidate metadata, never the head text.
        if !already_imported
            && !imported.retry_last.contains_key(&group_key)
            && !group.offer(candidate.size, &mut warnings)
        {
            if let Some(folder) = folder {
                full_folders.insert(folder, group_key.clone());
            }
            continue;
        }
        group.files.push(ConversationFile {
            identity: Some(blake3::hash(located.head_key.as_bytes())),
            already_imported,
            codex_names: (candidate.source == ImportSource::Codex)
                .then(|| Arc::clone(&codex_names)),
            candidate,
            project,
        });
    }
    if !heads.cancel.is_cancelled() {
        heads.cache.resume_search(resume);
    }
    for (key, history) in imported.retry_last.iter() {
        if let Some(group) = groups.get_mut(key) {
            let mut files = std::mem::take(&mut group.files);
            history.order(&mut files, |file| &file.candidate);
            files.retain(|file| {
                file.already_imported || group.offer(file.candidate.size, &mut warnings)
            });
            group.files = files;
        }
    }
    let now = Utc::now();
    let recent = chrono::TimeDelta::days(RECOMMENDED_AGE_DAYS);
    let mut projects = Vec::with_capacity(groups.len());
    for group in groups.values() {
        if heads.cancel.is_cancelled() {
            break;
        }
        let importable = group
            .files
            .iter()
            .filter(|file| !file.already_imported)
            .count() as u32;
        let recommended = group.git
            && !registered.contains(&canonical(&group.path.display().to_string()))
            && group.files.len() as u32 >= RECOMMENDED_CONVERSATIONS
            && now - group.last_active <= recent;
        projects.push(ImportProject {
            key: group.key.clone(),
            path: group.path.display().to_string(),
            name: group.name.clone(),
            git: group.git,
            last_active: group.last_active,
            conversations: group.files.len() as u32,
            importable,
            recommended,
        });
    }
    projects.sort_by(|left, right| {
        right
            .recommended
            .cmp(&left.recommended)
            .then_with(|| right.git.cmp(&left.git))
            .then_with(|| right.last_active.cmp(&left.last_active))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    warnings.sort();
    warnings.dedup();
    ScanOutcome {
        scan: ImportScan {
            projects,
            warnings,
            scanned_at: now,
        },
        groups,
        #[cfg(test)]
        peeks,
    }
}

/// Every transcript of both harnesses that is small enough to read, newest
/// first.
fn discover_all(
    claude_home: &Path,
    codex_home: &Path,
    warnings: &mut Vec<String>,
    cancel: &Cancel,
) -> Vec<Candidate> {
    let mut candidates = scan_sources(warnings, |source, warnings| match source {
        ImportSource::ClaudeCode => discover(
            claude_home.join("projects"),
            source,
            false,
            warnings,
            cancel,
        ),
        ImportSource::Codex => {
            discover(codex_home.join("sessions"), source, true, warnings, cancel)
        }
    });
    if cancel.is_cancelled() {
        return Vec::new();
    }
    candidates.retain(|candidate| {
        if candidate.size > MAX_FILE_BYTES {
            warnings.push("A transcript larger than 4 GiB was skipped.".to_owned());
            return candidate.rewind_session().is_some();
        }
        candidate.size > 0 || candidate.rewind_session().is_some()
    });
    candidates.sort_by(|left, right| {
        right
            .mtime
            .cmp(&left.mtime)
            .then_with(|| right.rewind_name().cmp(&left.rewind_name()))
            .then_with(|| left.path.cmp(&right.path))
    });
    candidates
}

/// Only the two independent directory walks overlap. Preserve the original
/// order for warnings, ties, and everything subject to a project quota.
fn scan_sources(
    warnings: &mut Vec<String>,
    scan: impl Fn(ImportSource, &mut Vec<String>) -> Vec<Candidate> + Sync,
) -> Vec<Candidate> {
    std::thread::scope(|scope| {
        let codex = std::thread::Builder::new().spawn_scoped(scope, || {
            let mut second = Vec::new();
            (scan(ImportSource::Codex, &mut second), second)
        });
        let mut candidates = scan(ImportSource::ClaudeCode, warnings);
        match codex {
            Ok(worker) => {
                let (more, mut second) = worker.join().expect("Codex directory scan");
                candidates.extend(more);
                warnings.append(&mut second);
            }
            Err(_) => candidates.extend(scan(ImportSource::Codex, warnings)),
        }
        candidates
    })
}

/// A transcript whose head was read, placed in its project.
struct Located {
    peek: Peek,
    /// The project's grouping key.
    key: String,
    /// The project's main checkout or folder.
    path: PathBuf,
    name: String,
    git: bool,
    /// The identity the head gives the conversation.
    head_key: String,
    /// The claim that already imported it.
    claim: Option<String>,
}

/// What reading a transcript's head found.
enum Examined {
    Located(Box<Located>),
    /// A session lookup could not establish the project. Only a native
    /// session id can rule this file out for a named lookup.
    Deferred(Option<String>),
    /// Nothing to offer, and nothing the person needs to hear about.
    Hidden,
    Commands,
    /// Not importable, and why.
    Unusable(String),
}

/// Shared only within one scan. If zstd is absent, make one failed
/// process launch, even for an archive containing many rollouts.
#[derive(Default)]
struct Heads {
    cache: cache::HeadCache,
    lookup: bool,
    search_spent: u64,
    identities: HashMap<PathBuf, Result<Checkout, SkipReason>>,
    cancel: Cancel,
    missing_decoder: bool,
    // Discovery is newest first. A refusal must never make an older
    // version authoritative, even after the next retry changes the order.
    seen: HashSet<(ImportSource, blake3::Hash)>,
}

/// Reads one transcript's head and decides whether it may be offered at all.
fn examine(
    candidate: &Candidate,
    home: &Path,
    imported: &ImportedSources,
    heads: &mut Heads,
    search: bool,
) -> Examined {
    let allowance = if search {
        FOLDER_SEARCH_BYTES - heads.search_spent
    } else {
        0
    };
    let bytes = Budget {
        remaining: MAX_FILE_BYTES.into(),
        cancel: heads.cancel.clone(),
        search: allowance.into(),
        deferred: false.into(),
        lookup: heads.lookup,
    };
    let peek = heads
        .cache
        .preview(candidate, &bytes, || match candidate.source {
            _ if candidate.size > MAX_FILE_BYTES => Err(SkipReason::ByteLimit),
            ImportSource::ClaudeCode => claude::peek(&candidate.path, &bytes),
            ImportSource::Codex if heads.missing_decoder && input::compressed(&candidate.path) => {
                Err(SkipReason::MissingDecoder)
            }
            ImportSource::Codex => codex::peek(&candidate.path, &bytes),
        });
    heads.search_spent += allowance - bytes.search.get();
    // Claude sidechains share the main transcript's id. An invisible
    // copy must not reserve it. Codex rewinds supersede even on failure.
    let invisible = candidate.source == ImportSource::ClaudeCode
        && peek.as_ref().is_ok_and(|head| !head.has_visible);
    // Use the native filename only to withhold older revisions when a
    // damaged rewind cannot even supply its header. Never claim by that name.
    let session = peek
        .as_ref()
        .ok()
        .and_then(|head| head.session_id.as_deref())
        .or_else(|| candidate.rewind_session());
    // A deferred preview still withholds older copies from the list.
    let hidden = invisible
        || session.is_some_and(|id| {
            !heads
                .seen
                .insert((candidate.source, blake3::hash(id.as_bytes())))
        });
    if heads.lookup && bytes.deferred.get() {
        return Examined::Deferred(
            peek.ok()
                .filter(|p| p.named_session)
                .and_then(|p| p.session_id),
        );
    }
    if hidden {
        return Examined::Hidden;
    }
    let peek = match peek {
        Ok(peek) => peek,
        Err(SkipReason::Empty) => return Examined::Hidden,
        Err(SkipReason::OnlyCommands) => return Examined::Commands,
        Err(reason @ SkipReason::MissingDecoder) => {
            heads.missing_decoder = true;
            return Examined::Unusable(reason.message().to_owned());
        }
        Err(reason) => {
            return Examined::Unusable(format!(
                "{} ({})",
                reason.message(),
                candidate.path.display()
            ));
        }
    };
    // A session that only wrote setup metadata has no conversation to offer,
    // and must not use up the project's quota.
    if !peek.has_visible && candidate.rewind_session().is_some() {
        return Examined::Unusable(format!(
            "A Codex rewind has no readable history ({})",
            candidate.path.display()
        ));
    }
    if !peek.has_visible
        || is_under_downloads(&peek.cwd, home)
        || peek.missing.iter().any(|p| is_under_downloads(p, home))
    {
        return Examined::Hidden;
    }
    let identity = heads
        .identities
        .entry(peek.cwd.clone())
        .or_insert_with(|| checkout(&peek.cwd));
    let Ok(Checkout { path, name, git }) = identity else {
        return Examined::Unusable(format!(
            "A conversation ran in {}, which no longer exists or could not be resolved.",
            peek.cwd.display()
        ));
    };
    let key = format!("path:{}", path.display());
    let head_key = imported_key(
        candidate.source,
        peek.session_id.as_deref(),
        &candidate.path,
        candidate.size,
    );
    let claim = imported
        .claim(&candidate.path, &head_key, peek.named_session)
        .map(str::to_owned);
    Examined::Located(Box::new(Located {
        peek,
        key,
        path: path.clone(),
        name: name.clone(),
        git: *git,
        head_key,
        claim,
    }))
}

/// Check between entries, including failed entries, before asking the
/// filesystem for another one. Both source walks share the same flag.
fn directory_entries(
    path: impl AsRef<Path>,
    cancel: &Cancel,
) -> std::io::Result<impl Iterator<Item = std::fs::DirEntry>> {
    if cancel.is_cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let mut entries = std::fs::read_dir(path)?;
    Ok(std::iter::from_fn(move || {
        if cancel.is_cancelled() {
            None
        } else {
            entries.next()
        }
    })
    .flatten())
}

/// Lists transcripts under one harness root.
///
/// Claude keeps `projects/<project>/*.jsonl`; Codex keeps
/// `sessions/YYYY/MM/DD/rollout-*.jsonl`.
fn discover(
    root: PathBuf,
    source: ImportSource,
    codex: bool,
    warnings: &mut Vec<String>,
    cancel: &Cancel,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    if cancel.is_cancelled() || !root.is_dir() {
        return candidates;
    }
    if codex {
        let Ok(years) = directory_entries(&root, cancel) else {
            warnings.push(format!("Could not read {}.", root.display()));
            return candidates;
        };
        for year in years {
            if !year.path().is_dir() {
                continue;
            }
            let Ok(months) = directory_entries(year.path(), cancel) else {
                continue;
            };
            for month in months {
                if !month.path().is_dir() {
                    continue;
                }
                let Ok(days) = directory_entries(month.path(), cancel) else {
                    continue;
                };
                for day in days {
                    collect_files(&day.path(), source, true, &mut candidates, cancel);
                }
            }
        }
    } else {
        let Ok(projects) = directory_entries(&root, cancel) else {
            warnings.push(format!("Could not read {}.", root.display()));
            return candidates;
        };
        for project in projects {
            if project.path().is_dir() {
                collect_files(&project.path(), source, false, &mut candidates, cancel);
            }
        }
    }
    candidates
}

fn collect_files(
    directory: &Path,
    source: ImportSource,
    rollout_only: bool,
    out: &mut Vec<Candidate>,
    cancel: &Cancel,
) {
    let Ok(entries) = directory_entries(directory, cancel) else {
        return;
    };
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if rollout_only {
            if !name.starts_with("rollout-") || codex::rollout_stem(&name).is_none() {
                continue;
            }
        } else if !name.ends_with(".jsonl") {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let mtime = metadata
            .modified()
            .ok()
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(Utc::now);
        out.push(Candidate {
            source,
            path,
            size: metadata.len(),
            mtime,
        });
    }
}

/// A record count that skips a transcript past the limit.
pub(crate) fn record_limit(records: usize) -> Result<(), SkipReason> {
    if records > MAX_RECORDS {
        Err(SkipReason::TooManyRecords)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    mod legacy;

    use super::*;
    use crate::journal::{ImportedOrigin, ImportedSourceRecord, SqliteJournal};

    #[test]
    fn github_remotes_become_owner_name() {
        for url in [
            "https://github.com/acme/api.git",
            "git@github.com:acme/api.git",
            "ssh://git@github.com/acme/api.git",
            "git://github.com/acme/api",
        ] {
            assert_eq!(github_repository(url).as_deref(), Some("acme/api"), "{url}");
        }
        assert_eq!(github_repository("https://gitlab.com/acme/api.git"), None);
    }

    #[test]
    fn cancelling_discovery_stops_both_open_directory_walks() {
        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join("projects/api");
        let codex = home.path().join("sessions/2026/11/20");
        for dir in [&claude, &codex] {
            std::fs::create_dir_all(dir).unwrap();
            for file in ["rollout-a.jsonl", "rollout-b.jsonl"] {
                std::fs::write(dir.join(file), "{}").unwrap();
            }
        }
        let heads = Heads::default();
        let mut projects = directory_entries(&claude, &heads.cancel).unwrap();
        let mut sessions = directory_entries(&codex, &heads.cancel).unwrap();
        assert!(projects.next().is_some());
        assert!(sessions.next().is_some());
        drop(StopOnDrop(heads.cancel.clone()));
        assert!(projects.next().is_none());
        assert!(sessions.next().is_none());
        assert!(directory_entries(&codex, &heads.cancel).is_err());
    }

    #[test]
    fn independent_walks_overlap_but_warnings_stay_in_source_order() {
        let (done, wait) = std::sync::mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        let mut warnings = Vec::new();
        scan_sources(&mut warnings, |source, warnings| {
            match source {
                ImportSource::ClaudeCode => {
                    wait.lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    warnings.push("Claude".into());
                }
                ImportSource::Codex => {
                    warnings.push("Codex".into());
                    done.send(()).unwrap();
                }
            }
            Vec::new()
        });
        assert_eq!(warnings, ["Claude", "Codex"]);
    }

    #[test]
    fn retries_rotate_past_a_full_batch_and_a_full_attempt_history() {
        let batch = MAX_CONVERSATIONS_PER_PROJECT as usize;
        for count in [batch + 1, MAX_DEFERRED + batch + 1] {
            let candidates = (0..count)
                .map(|n| Candidate {
                    path: PathBuf::from(format!("{n}.jsonl")),
                    source: ImportSource::ClaudeCode,
                    mtime: Utc::now(),
                    size: 10,
                })
                .collect::<Vec<_>>();
            let mut attempts = RetryOrder::default();
            let mut tried = HashSet::new();
            for _ in 0..count.div_ceil(batch) {
                let mut scan = candidates.clone();
                attempts.order(&mut scan, |file| file);
                for file in scan.into_iter().take(batch) {
                    tried.insert(file.path.clone());
                    attempts.defer(&file);
                }
            }
            assert_eq!(tried.len(), count);
            assert!(attempts.0.len() <= MAX_DEFERRED);
            let mut scan = candidates.clone();
            attempts.order(&mut scan, |file| file);
            // The next retry starts with the least recently tried file.
            assert_eq!(scan[0], candidates[batch * count.div_ceil(batch) % count]);
        }
    }

    #[test]
    fn positions_distinguish_duplicate_messages_and_both_edges_of_a_pinned_request() {
        for (total, first, ranges) in [
            (200, 1, vec![]),
            (201, 1, vec![(1, 2, 2)]),
            (201, 2, vec![(0, 1, 1)]),
            (205, 3, vec![(0, 1, 2), (1, 4, 6)]),
            (205, 206, vec![(0, 1, 5)]),
        ] {
            let mut history = History::new();
            let at = Utc::now();
            for index in 1..=total {
                history.push(KeptMessage {
                    role: if index < first {
                        MessageRole::Assistant
                    } else {
                        MessageRole::User
                    },
                    text: "repeat".into(),
                    at,
                });
            }
            assert_eq!(
                history
                    .gaps()
                    .iter()
                    .map(|gap| (gap.before, gap.start, gap.end))
                    .collect::<Vec<_>>(),
                ranges
            );
            assert_eq!(history.finish().unwrap().len(), 200);
        }
    }

    #[test]
    fn the_kept_history_keeps_the_first_request_and_the_newest_messages() {
        let mut history = History::new();
        history.push(KeptMessage {
            role: MessageRole::User,
            text: "original".into(),
            at: Utc::now(),
        });
        for index in 0..300 {
            history.push(KeptMessage {
                role: MessageRole::Assistant,
                text: format!("message {index}"),
                at: Utc::now(),
            });
        }
        let messages = history.finish().expect("messages");
        assert_eq!(messages.len(), MAX_KEPT_MESSAGES);
        assert_eq!(messages[0].text, "original");
        assert_eq!(messages.last().expect("last").text, "message 299");
    }

    #[test]
    fn a_long_first_prompt_is_stored_whole() {
        let mut history = History::new();
        let text = "x".repeat(70_000);
        history.push(KeptMessage {
            role: MessageRole::User,
            text: text.clone(),
            at: Utc::now(),
        });
        let messages = history.finish().expect("messages");
        assert_eq!(messages[0].text.len(), 70_000);
        assert_eq!(messages[0].text, text);
    }

    #[test]
    fn a_long_conversation_keeps_every_message_within_the_count_ceiling() {
        let mut history = History::new();
        for index in 0..200 {
            history.push(KeptMessage {
                role: if index % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                text: format!("{index}: {}", "y".repeat(1_500)),
                at: Utc::now(),
            });
        }
        let messages = history.finish().expect("messages");
        assert_eq!(messages.len(), 200);
        assert!(
            messages
                .iter()
                .map(|message| message.text.len())
                .sum::<usize>()
                > 300_000
        );
    }

    #[test]
    fn a_conversation_above_the_kept_text_limit_is_skipped() {
        let mut history = History::new();
        history.push(KeptMessage {
            role: MessageRole::User,
            text: "x".repeat(MAX_KEPT_BYTES + 1),
            at: Utc::now(),
        });
        assert_eq!(history.finish().err(), Some(SkipReason::TooMuchText));
    }

    #[test]
    fn an_overflowing_conversation_stops_holding_text_at_once() {
        let mut history = History::new();
        let chunk = "x".repeat(12 * 1024 * 1024);
        for _ in 0..3 {
            history.push(KeptMessage {
                role: MessageRole::User,
                text: chunk.clone(),
                at: Utc::now(),
            });
        }
        assert_eq!(
            history.retained_bytes(),
            0,
            "the window was released instead of growing toward the file size"
        );
        assert_eq!(history.retained_len(), 0);
        // Later messages are not retained either.
        history.push(KeptMessage {
            role: MessageRole::Assistant,
            text: chunk,
            at: Utc::now(),
        });
        assert_eq!(history.retained_len(), 0);
        assert_eq!(history.finish().err(), Some(SkipReason::TooMuchText));
    }

    fn claude_transcript(cwd: &Path, session: &str, prompt: &str) -> String {
        claude_transcript_with_session(cwd, Some(session), prompt)
    }

    /// A transcript whose records name no session id at all.
    fn claude_transcript_with_session(cwd: &Path, session: Option<&str>, prompt: &str) -> String {
        let mut user = serde_json::json!({
            "type": "user",
            "cwd": cwd.display().to_string(),
            "timestamp": "2026-11-20T10:00:00Z",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
        });
        let mut assistant = serde_json::json!({
            "type": "assistant",
            "cwd": cwd.display().to_string(),
            "timestamp": "2026-11-20T10:00:01Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-5",
                "content": [{"type": "text", "text": "done"}],
            },
        });
        if let Some(session) = session {
            user["sessionId"] = serde_json::json!(session);
            assistant["sessionId"] = serde_json::json!(session);
        }
        format!("{user}\n{assistant}\n")
    }

    fn imported_claim(path: &Path, key: &str) -> ImportedSources {
        let mut imported = ImportedSources::default();
        imported.keys.insert(key.to_owned());
        imported
            .by_path
            .insert(path.display().to_string(), vec![key.to_owned()]);
        imported
    }

    #[test]
    fn a_transcript_replaced_by_another_session_is_offered() {
        let path = PathBuf::from("/home/me/.claude/projects/-code-api/conversation.jsonl");
        let shown = path.display().to_string();
        let imported = imported_claim(
            &path,
            &rein_protocol::source_key(ImportSource::ClaudeCode, Some("session-a"), &shown),
        );

        assert!(
            imported.contains_transcript(
                &path,
                &rein_protocol::source_key(ImportSource::ClaudeCode, Some("session-a"), &shown),
                true
            ),
            "the same session is not offered again"
        );
        assert!(
            !imported.contains_transcript(
                &path,
                &rein_protocol::source_key(ImportSource::ClaudeCode, Some("session-b"), &shown),
                true
            ),
            "an explicit, different session id at the same path is a new conversation"
        );
        // The head named no session of its own, so the path claim hides the
        // transcript even though the peek's provisional key is the file name.
        assert!(
            imported.contains_transcript(&path, "claude_code:conversation", false),
            "a late session id is still recognised by the path claim"
        );
    }

    #[test]
    fn a_late_session_id_spelled_like_a_path_key_stays_hidden() {
        let path = PathBuf::from("/home/me/.claude/projects/-code-api/conversation.jsonl");
        let shown = path.display().to_string();
        let digest = "a".repeat(64);
        // The id the full parse found is the whole tail of a canonical path
        // key. The stored claim still says it is a session claim.
        let id = format!("path:{shown}:42:{digest}");
        let key = rein_protocol::source_key(ImportSource::ClaudeCode, Some(&id), &shown);
        assert!(
            !rein_protocol::path_keyed_source_key(&key),
            "the claim kind is stored, not guessed from the id"
        );
        let imported = imported_claim(&path, &key);

        // The scan's head read named no session, so it knows only the file.
        let head_key =
            rein_protocol::path_source_key(ImportSource::ClaudeCode, &shown, 42, &digest);
        assert!(rein_protocol::path_keyed_source_key(&head_key));
        assert!(
            imported.contains_transcript(&path, &head_key, false),
            "the session claim recorded for the path still hides the transcript"
        );
        assert!(imported.contains_transcript(&path, &key, true));
    }

    #[test]
    fn a_session_id_and_a_path_key_spelled_the_same_do_not_collide() {
        let digest = "a".repeat(64);
        let path_key =
            rein_protocol::path_source_key(ImportSource::Codex, "/tmp/a.jsonl", 42, &digest);
        let id = path_key
            .strip_prefix("codex:")
            .expect("a path key names its source");
        let session_key = rein_protocol::source_key(ImportSource::Codex, Some(id), "/tmp/a.jsonl");
        assert_ne!(session_key, path_key);

        let other = PathBuf::from("/tmp/other.jsonl");
        let mut imported = ImportedSources::default();
        imported.keys.insert(session_key.clone());
        imported.keys.insert(path_key.clone());
        imported
            .by_path
            .insert(other.display().to_string(), vec![session_key.clone()]);
        imported
            .by_path
            .insert("/tmp/a.jsonl".to_owned(), vec![path_key.clone()]);

        assert!(
            imported.contains(&session_key),
            "the session claim is stored"
        );
        assert!(imported.contains(&path_key), "the path claim is stored too");
        assert!(
            imported.contains_path(&other),
            "the session claim still hides its transcript by path"
        );
        assert!(
            !imported.contains_path(Path::new("/tmp/a.jsonl")),
            "the path claim is a file version, not a conversation"
        );
    }

    #[test]
    fn a_restored_version_counts_for_a_full_folder() {
        let home = tempfile::tempdir().expect("home");
        let home_path = home.path();
        let workspace = home_path.join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home_path.join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        // Fill the project's quota, with one more so the scan reaches its cap
        // before the restored transcript.
        for index in 0..MAX_CONVERSATIONS_PER_PROJECT + 1 {
            let session = format!("session-{index:03}");
            std::fs::write(
                project.join(format!("{session}.jsonl")),
                claude_transcript(&workspace, &session, &format!("conversation {index}")),
            )
            .expect("transcript");
        }

        let path = project.join("restored.jsonl");
        let shown = path.display().to_string();
        std::fs::write(&path, "first body\n").expect("first transcript");
        let first_size = std::fs::metadata(&path).expect("metadata").len();
        let first = rein_protocol::path_source_key(
            ImportSource::ClaudeCode,
            &shown,
            first_size,
            &content_fingerprint(&path, first_size),
        );

        // Rewritten and imported as another conversation.
        std::fs::write(&path, "second body, longer than the first\n").expect("rewritten");
        let second_size = std::fs::metadata(&path).expect("metadata").len();
        assert_ne!(second_size, first_size);
        let second = rein_protocol::path_source_key(
            ImportSource::ClaudeCode,
            &shown,
            second_size,
            &content_fingerprint(&path, second_size),
        );

        // Restored to the version that was imported first, and made the oldest
        // so the quota fills before the scan reaches it.
        std::fs::write(&path, "first body\n").expect("restored");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("restored transcript")
            .set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
            )
            .expect("old mtime");

        // The journal's own loader reads the claims back; both versions of the
        // file were imported, so both claims must survive it.
        let imported = ImportedSources::from_records(vec![
            ImportedSourceRecord {
                key: first,
                thread_id: rein_protocol::ThreadId::new("th_first"),
                path: shown.clone(),
                imported_at: Utc::now(),
            },
            ImportedSourceRecord {
                key: second,
                thread_id: rein_protocol::ThreadId::new("th_second"),
                path: shown,
                imported_at: Utc::now(),
            },
        ]);
        assert!(
            imported.covers_file(&path, first_size),
            "every claim for the path counts, not only the newest"
        );
        assert!(
            !imported.covers_file(&path, second_size),
            "the newer version is not the file that is here"
        );

        let outcome = scan_blocking(
            home_path,
            &home_path.join(".claude"),
            &home_path.join(".codex"),
            &imported,
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(outcome.scan.projects.len(), 1);
        assert_eq!(
            outcome.scan.projects[0].conversations,
            MAX_CONVERSATIONS_PER_PROJECT + 1,
            "the restored version still counts for its project"
        );
        assert_eq!(
            outcome.scan.projects[0].importable, MAX_CONVERSATIONS_PER_PROJECT,
            "the restored version is not offered again"
        );
    }

    /// Opens a database as an older daemon left it, letting the journal run its
    /// one-time claim upgrade.
    async fn upgraded_journal(
        database: &Path,
        threads: &[(&str, &str)],
        claims: &[(&str, &str, &str)],
    ) -> SqliteJournal {
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(database)
                .create_if_missing(true),
        )
        .await
        .expect("old database");
        sqlx::query(
            "CREATE TABLE daemon_imported_sources (
                source_key  TEXT PRIMARY KEY,
                thread_id   TEXT NOT NULL,
                path        TEXT NOT NULL,
                imported_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .expect("old claims table");
        // Even the first journal stored harness and resume_id. A two-column
        // stand-in cannot exercise the indexes and triggers created on open.
        legacy::create_import_threads(&pool).await;
        for (thread_id, imported_json) in threads {
            let origin: ImportedOrigin = serde_json::from_str(imported_json).unwrap();
            sqlx::query(
                "INSERT INTO daemon_threads
                 (thread_id, host, harness, title, workspace_path, model, created_at,
                  usage_json, resume_id, imported_json)
                 VALUES (?, 'host_local', ?, 'Imported', '/tmp/work', 'm',
                         '2026-11-20T10:00:00Z', '{}', ?, ?)",
            )
            .bind(thread_id)
            .bind(origin.source.as_str())
            .bind(origin.session_id)
            .bind(imported_json)
            .execute(&pool)
            .await
            .expect("old thread");
        }
        for (key, thread_id, path) in claims {
            sqlx::query(
                "INSERT INTO daemon_imported_sources
                    (source_key, thread_id, path, imported_at)
                 VALUES (?, ?, ?, '2026-11-20T10:00:00Z')",
            )
            .bind(key)
            .bind(thread_id)
            .bind(path)
            .execute(&pool)
            .await
            .expect("old claim");
        }
        pool.close().await;
        SqliteJournal::connect(database).await.expect("upgrade")
    }

    #[tokio::test]
    async fn an_upgrade_keeps_every_legacy_claim_with_its_own_thread_and_path() {
        let home = tempfile::tempdir().expect("home");
        let workspace = home.path().join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home.path().join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        let first = project.join("first.jsonl");
        let second = project.join("second.jsonl");
        std::fs::write(
            &first,
            claude_transcript_with_session(&workspace, Some("abc"), "first"),
        )
        .expect("first transcript");
        // The second claim's own session id is spelled `session:abc`, which the
        // old migration renamed on top of the first claim's new key.
        std::fs::write(
            &second,
            claude_transcript_with_session(&workspace, Some("session:abc"), "second"),
        )
        .expect("second transcript");
        let first_shown = first.display().to_string();
        let second_shown = second.display().to_string();

        let database = home.path().join("old.db");
        let journal = upgraded_journal(
            &database,
            &[],
            &[
                ("claude_code:abc", "th_first", &first_shown),
                ("claude_code:session:abc", "th_second", &second_shown),
            ],
        )
        .await;

        let records = journal.list_imported_sources().await.unwrap();
        assert_eq!(records.len(), 2, "one claim was lost");
        let first_claim = records
            .iter()
            .find(|record| record.key == "claude_code:session:abc")
            .expect("the first claim");
        assert_eq!(first_claim.thread_id.as_str(), "th_first");
        assert_eq!(first_claim.path, first_shown);
        let second_claim = records
            .iter()
            .find(|record| record.key == "claude_code:session:session:abc")
            .expect("the second claim");
        assert_eq!(second_claim.thread_id.as_str(), "th_second");
        assert_eq!(second_claim.path, second_shown);

        // Opening the database again reclassifies nothing.
        drop(journal);
        let journal = SqliteJournal::connect(&database).await.expect("reopen");
        let again = journal.list_imported_sources().await.unwrap();
        assert_eq!(again.len(), 2);
        assert!(
            again
                .iter()
                .any(|record| record.key == "claude_code:session:abc"
                    && record.thread_id.as_str() == "th_first"
                    && record.path == first_shown)
        );
        assert!(
            again
                .iter()
                .any(|record| record.key == "claude_code:session:session:abc"
                    && record.thread_id.as_str() == "th_second"
                    && record.path == second_shown)
        );

        // Neither transcript is offered again.
        let imported = ImportedSources::from_records(again);
        let outcome = scan_blocking(
            home.path(),
            &home.path().join(".claude"),
            &home.path().join(".codex"),
            &imported,
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(outcome.scan.projects.len(), 1);
        assert_eq!(outcome.scan.projects[0].conversations, 2);
        assert_eq!(
            outcome.scan.projects[0].importable, 0,
            "an upgraded claim must still hide its own transcript"
        );
    }

    #[tokio::test]
    async fn an_upgrade_keeps_a_legacy_session_whose_id_looks_like_a_path() {
        let home = tempfile::tempdir().expect("home");
        let workspace = home.path().join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home.path().join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        let path = project.join("odd.jsonl");
        let shown = path.display().to_string();
        // The conversation's session id is spelled exactly like a canonical
        // path key, so nothing in the key itself says it is a session.
        let digest = "a".repeat(64);
        let id = format!("path:{shown}:42:{digest}");
        std::fs::write(
            &path,
            claude_transcript_with_session(&workspace, Some(&id), "odd session id"),
        )
        .expect("odd transcript");
        let size = std::fs::metadata(&path).expect("metadata").len();

        // An older daemon stored `source:<id>` for a session. Its thread still
        // records the id it came from, which says the claim is a session.
        let legacy_key = format!("claude_code:{id}");
        assert!(
            rein_protocol::path_keyed_source_key(&legacy_key),
            "the fixture's legacy key does look like a path claim"
        );
        let origin = ImportedOrigin {
            source: ImportSource::ClaudeCode,
            source_path: shown.clone(),
            session_id: Some(id.clone()),
            project_path: None,
            native_resume: true,
        };
        let imported_json = serde_json::to_string(&origin).expect("origin");
        let database = home.path().join("old.db");
        let journal = upgraded_journal(
            &database,
            &[("th_odd", &imported_json)],
            &[(legacy_key.as_str(), "th_odd", &shown)],
        )
        .await;

        let expected = rein_protocol::source_key(ImportSource::ClaudeCode, Some(&id), &shown);
        let records = journal.list_imported_sources().await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].key, expected,
            "the stored import metadata names the claim's kind"
        );

        let imported = ImportedSources::from_records(records);
        let outcome = scan_blocking(
            home.path(),
            &home.path().join(".claude"),
            &home.path().join(".codex"),
            &imported,
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(outcome.scan.projects.len(), 1);
        assert_eq!(outcome.scan.projects[0].conversations, 1);
        assert_eq!(
            outcome.scan.projects[0].importable, 0,
            "the upgraded scan must not offer the imported session again"
        );

        // A retry computes the same key, so the unique claim rejects it and no
        // second thread can be created.
        assert!(
            imported.contains(&imported_key(
                ImportSource::ClaudeCode,
                Some(&id),
                &path,
                size
            )),
            "a retried import finds the claim already stored"
        );
    }

    #[test]
    fn a_grown_path_claim_does_not_count_for_a_full_folder() {
        let home = tempfile::tempdir().expect("home");
        let path = home.path().join("rollout.jsonl");
        std::fs::write(&path, "first body\n").expect("transcript");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let key = rein_protocol::path_source_key(
            ImportSource::Codex,
            &path.display().to_string(),
            size,
            &content_fingerprint(&path, size),
        );
        let imported = imported_claim(&path, &key);

        assert!(imported.covers_file(&path, size), "the same file counts");
        assert!(
            !imported.covers_file(&path, size + 1),
            "a grown rollout is a new conversation, not the imported file"
        );
        assert!(
            !imported.contains_transcript(&path, "codex:path", false),
            "a path claim is not a session claim"
        );
    }

    #[test]
    fn a_path_claim_counts_only_content_it_pinned() {
        let home = tempfile::tempdir().expect("home");
        let path = home.path().join("rollout.jsonl");
        std::fs::write(&path, "first body\n").expect("transcript");
        let size = std::fs::metadata(&path).expect("metadata").len();
        let key = rein_protocol::path_source_key(
            ImportSource::Codex,
            &path.display().to_string(),
            size,
            &content_fingerprint(&path, size),
        );
        let imported = imported_claim(&path, &key);

        // Same size, different content: a transcript rewritten in place.
        std::fs::write(&path, "other body\n").expect("rewritten transcript");
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").len(),
            size,
            "the rewrite keeps the size"
        );
        assert!(
            !imported.covers_file(&path, size),
            "a same-size rewrite is a new conversation, not the imported file"
        );
    }

    #[test]
    fn a_session_claim_counts_for_any_size_of_its_file() {
        let path = PathBuf::from("/home/me/.claude/projects/-code-api/session.jsonl");
        let imported = imported_claim(&path, "claude_code:session");
        assert!(imported.covers_file(&path, 4_096));
    }

    /// Parsing a transcript must not hold the async runtime.
    ///
    /// A FIFO with no writer yet blocks the parser's file open. A single-worker
    /// runtime can deliver its heartbeat only while that read runs on the
    /// blocking pool: without `spawn_blocking` the worker is stuck until the
    /// writer arrives, so the heartbeat lands after the writer.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn parsing_a_transcript_does_not_stall_the_runtime() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("transcript.jsonl");
        let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        let made = unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) };
        assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());
        let workspace = dir.path().join("code");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let body = claude_transcript(&workspace, "fifo-session", "read from the pipe");

        // The writer waits, so the parse is blocked on the FIFO while the
        // heartbeat is due.
        let writer_at = Arc::new(Mutex::new(None::<Instant>));
        let writer_mark = Arc::clone(&writer_at);
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2_000));
            *writer_mark.lock().expect("mark") = Some(Instant::now());
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&writer_path)
                .expect("open fifo");
            file.write_all(body.as_bytes()).expect("write");
        });

        let heartbeat_at = Arc::new(Mutex::new(None::<Instant>));
        let heartbeat_mark = Arc::clone(&heartbeat_at);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            *heartbeat_mark.lock().expect("mark") = Some(Instant::now());
        });
        let parse_path = path.clone();
        let home = dir.path().to_owned();
        let parse = tokio::spawn(async move {
            let mut remaining = MAX_PROJECT_BYTES;
            parse_off_runtime(
                ImportSource::ClaudeCode,
                parse_path,
                &mut remaining,
                None,
                &home,
            )
            .await
        });

        let parsed = tokio::time::timeout(Duration::from_secs(20), parse)
            .await
            .expect("the parser finished")
            .expect("parser task");
        writer.join().expect("writer");
        let heartbeat = heartbeat_at.lock().expect("mark").expect("heartbeat ran");
        let written = writer_at.lock().expect("mark").expect("writer ran");
        assert!(
            heartbeat < written,
            "the runtime heartbeat waited for the transcript read: parsing ran inline"
        );
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(_) => panic!("the transcript from the FIFO parsed"),
        };
        assert_eq!(
            parsed.messages.first().expect("first message").text,
            "read from the pipe"
        );
    }

    /// rein's own agents save their conversations where a terminal's do.
    /// Importing one would make a second thread write to it.
    #[test]
    fn a_conversation_a_thread_already_runs_is_not_offered() {
        let home = tempfile::tempdir().expect("home");
        let workspace = home.path().join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home.path().join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        for session in ["mine", "terminal"] {
            std::fs::write(
                project.join(format!("{session}.jsonl")),
                claude_transcript(&workspace, session, "fix the parser"),
            )
            .expect("transcript");
        }
        let offered = |sessions: Vec<(rein_protocol::HarnessKind, String)>| {
            let imported = ImportedSources {
                owned: session::owned_keys(sessions),
                ..ImportedSources::default()
            };
            let outcome = scan_blocking(
                home.path(),
                &home.path().join(".claude"),
                &home.path().join(".codex"),
                &imported,
                &HashSet::new(),
                Heads::default(),
            );
            outcome
                .scan
                .projects
                .iter()
                .map(|p| p.importable)
                .sum::<u32>()
        };
        assert_eq!(offered(Vec::new()), 2);
        assert_eq!(
            offered(vec![(
                rein_protocol::HarnessKind::ClaudeCode,
                "mine".into()
            )]),
            1
        );
        // The same id under another harness is another conversation.
        assert_eq!(
            offered(vec![(rein_protocol::HarnessKind::Codex, "mine".into())]),
            2
        );
    }

    #[test]
    fn a_full_project_stops_reading_heads_and_keeps_already_imported_sources() {
        let home = tempfile::tempdir().expect("home");
        let home_path = home.path();
        let workspace = home_path.join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home_path.join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        for index in 0..(MAX_CONVERSATIONS_PER_PROJECT + 2) {
            let session = format!("session-{index:03}");
            std::fs::write(
                project.join(format!("{session}.jsonl")),
                claude_transcript(&workspace, &session, &format!("conversation {index}")),
            )
            .expect("transcript");
        }

        let outcome = scan_blocking(
            home_path,
            &home_path.join(".claude"),
            &home_path.join(".codex"),
            &ImportedSources::default(),
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(outcome.scan.projects.len(), 1);
        assert_eq!(
            outcome.scan.projects[0].conversations, MAX_CONVERSATIONS_PER_PROJECT,
            "the project offers its newest conversations only"
        );
        assert_eq!(
            outcome.peeks,
            u64::from(MAX_CONVERSATIONS_PER_PROJECT) + 1,
            "once the quota is full, later heads are not read"
        );

        // An already-imported source in the full folder is still recognised,
        // so it keeps its place rather than vanishing from the list.
        let old = project.join("session-000.jsonl");
        let mut imported = ImportedSources::default();
        let old_key = rein_protocol::source_key(
            ImportSource::ClaudeCode,
            Some("session-000"),
            &old.display().to_string(),
        );
        imported.keys.insert(old_key.clone());
        imported
            .by_path
            .insert(old.display().to_string(), vec![old_key]);
        let outcome = scan_blocking(
            home_path,
            &home_path.join(".claude"),
            &home_path.join(".codex"),
            &imported,
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(outcome.scan.projects[0].conversations, 101);
        assert_eq!(outcome.scan.projects[0].importable, 100);
    }

    #[test]
    fn a_full_folder_counts_an_imported_transcript_that_names_no_session() {
        let home = tempfile::tempdir().expect("home");
        let home_path = home.path();
        let workspace = home_path.join("code").join("api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let project = home_path.join(".claude/projects/-code-api");
        std::fs::create_dir_all(&project).expect("project dir");
        for index in 0..MAX_CONVERSATIONS_PER_PROJECT + 1 {
            let session = format!("session-{index:03}");
            let body = claude_transcript(&workspace, &session, &format!("conversation {index}"));
            std::fs::write(project.join(format!("{session}.jsonl")), body).expect("transcript");
        }
        // The oldest transcript names no session id, and its file stem trims
        // to nothing, so even the file-name fallback is empty: its identity is
        // the path, size and fingerprint, never a session.
        let old = project.join(" .jsonl");
        std::fs::write(
            &old,
            claude_transcript_with_session(&workspace, None, "oldest"),
        )
        .expect("oldest transcript");
        // Make it the oldest transcript, so the quota fills before the scan
        // reaches it and it is only recognised by its stored claim.
        std::fs::File::options()
            .write(true)
            .open(&old)
            .expect("old transcript")
            .set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
            )
            .expect("old mtime");
        let old_size = std::fs::metadata(&old).expect("old metadata").len();
        let old_key = rein_protocol::path_source_key(
            ImportSource::ClaudeCode,
            &old.display().to_string(),
            old_size,
            &content_fingerprint(&old, old_size),
        );
        assert!(
            rein_protocol::path_keyed_source_key(&old_key),
            "the oldest transcript is claimed by its path"
        );
        let imported = imported_claim(&old, &old_key);

        let outcome = scan_blocking(
            home_path,
            &home_path.join(".claude"),
            &home_path.join(".codex"),
            &imported,
            &HashSet::new(),
            Heads::default(),
        );
        assert_eq!(
            outcome.peeks,
            u64::from(MAX_CONVERSATIONS_PER_PROJECT) + 1,
            "the quota filled before the oldest transcript was reached"
        );
        assert_eq!(
            outcome.scan.projects[0].conversations, 101,
            "the imported, id-less transcript still counts for its project"
        );
        assert_eq!(
            outcome.scan.projects[0].importable, 100,
            "it is not offered again"
        );
    }

    fn group() -> Group {
        Group {
            key: "path:/work/api".into(),
            path: PathBuf::from("/work/api"),
            name: "api".into(),
            git: true,
            last_active: Utc::now(),
            files: Vec::new(),
            bytes: 0,
            attempts: 0,
            limited_count: false,
            limited_bytes: false,
        }
    }

    #[test]
    fn a_project_offers_at_most_a_hundred_conversations_per_scan() {
        let mut group = group();
        for _ in 0..MAX_CONVERSATIONS_PER_PROJECT {
            assert_eq!(group.admit(1_024), Admission::Accepted);
        }
        assert_eq!(group.admit(1_024), Admission::TooMany);
    }

    #[test]
    fn a_project_reads_at_most_four_gigabytes_per_scan() {
        let mut group = group();
        let one_gib = 1024 * 1024 * 1024;
        assert_eq!(group.admit(3 * one_gib), Admission::Accepted);
        assert_eq!(group.admit(one_gib), Admission::Accepted);
        assert_eq!(group.admit(1), Admission::TooLarge);
    }

    #[test]
    fn downloads_is_recognised_through_a_symlink() {
        let home = tempfile::tempdir().expect("home");
        let real = home.path().join("real-downloads");
        std::fs::create_dir_all(real.join("thing")).expect("downloads");
        let link = home.path().join("Downloads");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        #[cfg(not(unix))]
        std::fs::create_dir_all(&link).expect("downloads dir");

        assert!(is_under_downloads(&real.join("thing"), home.path()));
        assert!(is_under_downloads(&link.join("thing"), home.path()));
        assert!(!is_under_downloads(
            &home.path().join("code/api"),
            home.path()
        ));
    }

    #[test]
    fn a_shortened_request_includes_the_ellipsis_in_its_byte_limit() {
        let exact = "x".repeat(100);
        assert_eq!(derive_title(&exact), exact);
        assert_eq!(
            derive_title(&"x".repeat(101)),
            format!("{}…", "x".repeat(97))
        );
        assert_eq!(
            derive_title(&"界".repeat(34)),
            format!("{}…", "界".repeat(32))
        );
    }
}
