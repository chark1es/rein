//! Memory as Markdown (ADR-240, text form).
//!
//! One scope (notes about the person, or one project) renders as one
//! Markdown file. Each `##` block is one note:
//!
//! ```markdown
//! # rein — project memory
//! <!-- rein memory · project rein (git:9f3c…) · Each "##" block is one note. Delete a block to archive it. -->
//!
//! ## SQLite writes use BEGIN IMMEDIATE
//! <!-- id=mem_0193ab4f… rev=4 kind=lesson pinned -->
//! A deferred BEGIN that upgrades to a write after sqlx queued a rollback fails with
//! "database is locked" despite busy_timeout. See #324.
//!
//! ## A new note written by hand
//! <!-- kind=fact -->
//! Body…
//! ```
//!
//! [`parse`] is strict and reports every problem with its line. [`plan`] turns
//! the parsed text into a change set against the notes in use: a block with
//! an id and changed fields is an update with a revision precondition, a
//! block without one is a new note of the person's, and an id missing from
//! the text is an archive. [`MemoryStore::apply_markdown`] applies it all or
//! nothing, in one write transaction, through the store's write path.
//!
//! A body line that would read as a note heading (`## …` or `##`) is written
//! with one more leading backslash and read back without it, so any body
//! survives the round trip.

use std::collections::{HashMap, HashSet};

use rein_protocol::memory::{MEMORY_BODY_MAX_BYTES, MEMORY_TITLE_MAX_CHARS};
use rein_protocol::memory_text::{
    MemoryMarkdownApply, MemoryMarkdownError, MemoryMarkdownErrorCode,
};
use rein_protocol::{Memory, MemoryId, MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus};
use sqlx::{QueryBuilder, Sqlite};

use crate::store::{
    COLUMNS, Change, NewMemory, live_duplicate, push_access, row_to_memory, store_error,
};
use crate::{Access, Actor, MemoryError, MemoryStore};

/// The revision-log reason of a note changed through the text.
pub const REASON_EDITED: &str = "edited as Markdown";
/// The revision-log reason of a note written in the text.
pub const REASON_WRITTEN: &str = "written as Markdown";
/// The revision-log reason of a note whose block was deleted.
pub const REASON_REMOVED: &str = "removed from the Markdown text";

const HINT: &str = "Each \"##\" block is one note. Delete a block to archive it.";

/// Which scope a text is for, and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Global (about the person) or project.
    pub scope_kind: MemoryScopeKind,
    /// `global`, or the project key.
    pub scope_id: String,
    /// The project's name; unused for global.
    pub label: String,
}

impl Header {
    /// The person's own notes.
    pub fn global() -> Self {
        Self {
            scope_kind: MemoryScopeKind::Global,
            scope_id: "global".into(),
            label: String::new(),
        }
    }

    /// One project.
    pub fn project(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            scope_kind: MemoryScopeKind::Project,
            scope_id: key.into(),
            label: label.into(),
        }
    }
}

/// Renders the notes of one scope in the text form.
pub fn render(header: &Header, notes: &[Memory]) -> String {
    let mut out = String::new();
    match header.scope_kind {
        MemoryScopeKind::Project => {
            out.push_str("# rein — project memory\n");
            let label = one_line(&header.label);
            let label = if label.is_empty() {
                "project".to_owned()
            } else {
                format!("project {label}")
            };
            out.push_str(&format!(
                "<!-- rein memory · {label} ({}) · {HINT} -->\n",
                one_line(&header.scope_id)
            ));
        }
        _ => {
            out.push_str("# rein — memory about you\n");
            out.push_str(&format!("<!-- rein memory · about you · {HINT} -->\n"));
        }
    }
    for note in notes {
        out.push('\n');
        out.push_str("## ");
        out.push_str(&note.title.split_whitespace().collect::<Vec<_>>().join(" "));
        out.push('\n');
        out.push_str(&format!(
            "<!-- id={} rev={} kind={}{} -->\n",
            note.id,
            note.revision,
            note.kind.unwrap_or(MemoryKind::Fact).as_str(),
            if note.pinned { " pinned" } else { "" }
        ));
        let body = note.body.replace("\r\n", "\n");
        for line in body.trim().lines() {
            out.push_str(&escape_line(line));
            out.push('\n');
        }
    }
    out
}

/// A label or key on one line that cannot close the header comment.
fn one_line(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("-->", "-- >")
}

/// Whether a line, past any leading backslashes, would read as a heading.
fn heading_after_backslashes(line: &str) -> bool {
    let rest = line.trim_start_matches('\\');
    is_heading(rest)
}

fn is_heading(line: &str) -> bool {
    line == "##" || line.starts_with("## ")
}

fn escape_line(line: &str) -> String {
    if heading_after_backslashes(line) {
        format!("\\{line}")
    } else {
        line.to_owned()
    }
}

fn unescape_line(line: &str) -> &str {
    if line.starts_with('\\') && heading_after_backslashes(line) {
        &line[1..]
    } else {
        line
    }
}

/// One `##` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The heading's line, from 1.
    pub line: u32,
    /// The comment line's number.
    pub meta_line: u32,
    /// The note it is, when it names one.
    pub id: Option<MemoryId>,
    /// The revision the text was read at.
    pub revision: Option<u32>,
    /// Its kind.
    pub kind: MemoryKind,
    /// Pinned.
    pub pinned: bool,
    /// The heading's text, as written.
    pub title: String,
    /// The body, unescaped and trimmed.
    pub body: String,
}

/// A parsed text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    /// The scope the header comment names, when it names one.
    pub scope: Option<(MemoryScopeKind, String)>,
    /// The notes, in order.
    pub blocks: Vec<Block>,
}

fn error(
    line: usize,
    code: MemoryMarkdownErrorCode,
    detail: Option<String>,
) -> MemoryMarkdownError {
    let message = match code {
        MemoryMarkdownErrorCode::TextBeforeFirstNote => {
            "only the title and comments may come before the first \"##\" note".to_owned()
        }
        MemoryMarkdownErrorCode::MissingMeta => {
            "a note needs a <!-- kind=… --> line right under its \"##\" title".to_owned()
        }
        MemoryMarkdownErrorCode::UnclosedComment => {
            "this comment does not close with --> on the same line".to_owned()
        }
        MemoryMarkdownErrorCode::BadMeta => format!(
            "rein does not understand \"{}\" here; use id=, rev=, kind= and pinned",
            detail.as_deref().unwrap_or_default()
        ),
        MemoryMarkdownErrorCode::BadKind => {
            "kind= must be preference, convention, fact or lesson".to_owned()
        }
        MemoryMarkdownErrorCode::BadRevision => {
            "id= and rev= go together, and rev= is a number".to_owned()
        }
        MemoryMarkdownErrorCode::DuplicateId => "this note's id is already used above".to_owned(),
        MemoryMarkdownErrorCode::UnknownNote => {
            "no note in use here has this id; remove id= and rev= to save it as a new note"
                .to_owned()
        }
        MemoryMarkdownErrorCode::Stale => format!(
            "this note changed since you opened the text (it is at revision {}); copy your \
             change, reload and edit again",
            detail.as_deref().unwrap_or("?")
        ),
        MemoryMarkdownErrorCode::Secret => {
            "this note looks like it holds a credential; rein does not keep those".to_owned()
        }
        MemoryMarkdownErrorCode::EmptyTitle => "a note needs a title after \"## \"".to_owned(),
        MemoryMarkdownErrorCode::TitleTooLong => {
            format!("a title is at most {MEMORY_TITLE_MAX_CHARS} characters")
        }
        MemoryMarkdownErrorCode::BodyTooLong => {
            format!("a note is at most {} KiB", MEMORY_BODY_MAX_BYTES / 1024)
        }
        MemoryMarkdownErrorCode::Invalid => detail.clone().unwrap_or_default(),
    };
    MemoryMarkdownError {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        code,
        detail,
        message,
    }
}

/// The scope a header comment names: `about you`, or `project <name> (<key>)`.
fn header_scope(comment: &str) -> Option<(MemoryScopeKind, String)> {
    let inner = comment.strip_prefix("rein memory")?;
    let mut parts = inner.split(" · ").map(str::trim);
    parts.next();
    let what = parts.next()?;
    if what == "about you" {
        return Some((MemoryScopeKind::Global, "global".into()));
    }
    let rest = what.strip_prefix("project")?;
    let open = rest.rfind('(')?;
    let close = rest.rfind(')')?;
    (close > open + 1).then(|| {
        (
            MemoryScopeKind::Project,
            rest[open + 1..close].trim().to_owned(),
        )
    })
}

/// The text of a one-line `<!-- … -->` comment, or an error for one that
/// does not close.
fn comment(line: &str) -> Option<Result<&str, ()>> {
    let rest = line.trim().strip_prefix("<!--")?;
    Some(rest.strip_suffix("-->").map(str::trim).ok_or(()))
}

/// Parses a text strictly. Every problem is reported with its line; a text
/// with any problem gives no blocks.
pub fn parse(text: &str) -> Result<Parsed, Vec<MemoryMarkdownError>> {
    let text = text.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let mut errors = Vec::new();
    let mut parsed = Parsed::default();
    let mut index = 0;
    let mut seen_title = false;
    // Before the first note: one `# ` title, comments, blank lines.
    while index < lines.len() && !is_heading(lines[index]) {
        let line = lines[index];
        let number = index + 1;
        index += 1;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(found) = comment(line) {
            match found {
                Ok(inner) => {
                    if parsed.scope.is_none() {
                        parsed.scope = header_scope(inner);
                    }
                }
                Err(()) => errors.push(error(
                    number,
                    MemoryMarkdownErrorCode::UnclosedComment,
                    None,
                )),
            }
        } else if line.starts_with("# ") && !seen_title {
            seen_title = true;
        } else {
            errors.push(error(
                number,
                MemoryMarkdownErrorCode::TextBeforeFirstNote,
                None,
            ));
        }
    }
    while index < lines.len() {
        // `lines[index]` is a heading.
        let heading = index + 1;
        let title = lines[index]
            .strip_prefix("##")
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        index += 1;
        while index < lines.len() && lines[index].trim().is_empty() {
            index += 1;
        }
        let meta = if index < lines.len() && !is_heading(lines[index]) {
            comment(lines[index]).map(|found| (index + 1, found))
        } else {
            None
        };
        let block_meta = match meta {
            None => {
                errors.push(error(heading, MemoryMarkdownErrorCode::MissingMeta, None));
                None
            }
            Some((number, Err(()))) => {
                errors.push(error(
                    number,
                    MemoryMarkdownErrorCode::UnclosedComment,
                    None,
                ));
                index += 1;
                None
            }
            Some((number, Ok(inner))) => {
                index += 1;
                match parse_meta(inner, number) {
                    Ok(meta) => Some((number, meta)),
                    Err(found) => {
                        errors.extend(found);
                        None
                    }
                }
            }
        };
        let mut body: Vec<&str> = Vec::new();
        while index < lines.len() && !is_heading(lines[index]) {
            body.push(unescape_line(lines[index]));
            index += 1;
        }
        if let Some((meta_line, meta)) = block_meta {
            parsed.blocks.push(Block {
                line: u32::try_from(heading).unwrap_or(u32::MAX),
                meta_line: u32::try_from(meta_line).unwrap_or(u32::MAX),
                id: meta.id,
                revision: meta.revision,
                kind: meta.kind,
                pinned: meta.pinned,
                title,
                body: body.join("\n").trim().to_owned(),
            });
        }
    }
    let mut ids: HashSet<&MemoryId> = HashSet::new();
    for block in &parsed.blocks {
        if let Some(id) = &block.id
            && !ids.insert(id)
        {
            errors.push(error(
                block.meta_line as usize,
                MemoryMarkdownErrorCode::DuplicateId,
                None,
            ));
        }
    }
    if errors.is_empty() {
        Ok(parsed)
    } else {
        errors.sort_by_key(|error| error.line);
        Err(errors)
    }
}

struct Meta {
    id: Option<MemoryId>,
    revision: Option<u32>,
    kind: MemoryKind,
    pinned: bool,
}

fn parse_meta(inner: &str, line: usize) -> Result<Meta, Vec<MemoryMarkdownError>> {
    let mut errors = Vec::new();
    let mut id: Option<MemoryId> = None;
    let mut revision: Option<Result<u32, ()>> = None;
    let mut kind: Option<Option<MemoryKind>> = None;
    let mut pinned = false;
    let mut seen: HashSet<&str> = HashSet::new();
    for token in inner.split_whitespace() {
        let (key, value) = token.split_once('=').unwrap_or((token, ""));
        let fresh = seen.insert(key);
        let bad = || {
            error(
                line,
                MemoryMarkdownErrorCode::BadMeta,
                Some(token.to_owned()),
            )
        };
        match key {
            "id" if fresh && !value.is_empty() => id = Some(MemoryId::new(value)),
            "rev" if fresh => revision = Some(value.parse::<u32>().map_err(|_| ())),
            "kind" if fresh => kind = Some(MemoryKind::parse(value)),
            "pinned" if fresh && !token.contains('=') => pinned = true,
            _ => errors.push(bad()),
        }
    }
    let kind = match kind {
        Some(Some(kind)) => Some(kind),
        _ => {
            errors.push(error(line, MemoryMarkdownErrorCode::BadKind, None));
            None
        }
    };
    let revision = match (&id, revision) {
        (Some(_), Some(Ok(revision))) => Some(revision),
        (None, None) => None,
        _ => {
            errors.push(error(line, MemoryMarkdownErrorCode::BadRevision, None));
            None
        }
    };
    match kind {
        Some(kind) if errors.is_empty() => Ok(Meta {
            id,
            revision,
            kind,
            pinned,
        }),
        _ => Err(errors),
    }
}

/// A change to one note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// The heading's line.
    pub line: u32,
    /// The note.
    pub id: MemoryId,
    /// The revision the text was read at.
    pub revision: u32,
    /// New title, when it changed.
    pub title: Option<String>,
    /// New body, when it changed.
    pub body: Option<String>,
    /// New kind, when it changed.
    pub kind: Option<MemoryKind>,
    /// New pin, when it changed.
    pub pinned: Option<bool>,
}

/// A new note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Create {
    /// The heading's line.
    pub line: u32,
    /// Title, cleaned.
    pub title: String,
    /// Body, cleaned.
    pub body: String,
    /// Kind.
    pub kind: MemoryKind,
    /// Pinned.
    pub pinned: bool,
}

/// A note whose block is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    /// The note.
    pub id: MemoryId,
    /// The revision the text was read at (its revision now when the client
    /// sent no baseline): the archive applies only at that revision.
    pub revision: u32,
    /// Its title, for the question.
    pub title: String,
}

/// What a text changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    /// Notes changed.
    pub updates: Vec<Update>,
    /// New notes.
    pub creates: Vec<Create>,
    /// Notes to archive.
    pub archives: Vec<Archive>,
}

impl ChangeSet {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.creates.is_empty() && self.archives.is_empty()
    }
}

/// A block's title and body, cleaned as the store cleans them, or the
/// problems with them (credentials by the pattern check; live values are
/// checked inside the write).
fn clean_block(block: &Block) -> Result<(String, String), Vec<MemoryMarkdownError>> {
    let mut errors = Vec::new();
    let line = block.line as usize;
    if block.title.is_empty() {
        errors.push(error(line, MemoryMarkdownErrorCode::EmptyTitle, None));
    } else if block.title.chars().count() > MEMORY_TITLE_MAX_CHARS {
        errors.push(error(line, MemoryMarkdownErrorCode::TitleTooLong, None));
    }
    if block.body.len() > MEMORY_BODY_MAX_BYTES {
        errors.push(error(line, MemoryMarkdownErrorCode::BodyTooLong, None));
    }
    for text in [&block.title, &block.body] {
        if let Some(kind) = crate::secrets::detect(text) {
            errors.push(error(
                line,
                MemoryMarkdownErrorCode::Secret,
                Some(kind.code().to_owned()),
            ));
            break;
        }
    }
    if errors.is_empty() {
        Ok((block.title.clone(), block.body.clone()))
    } else {
        Err(errors)
    }
}

/// Turns a parsed text into the change set against `current`, the notes in
/// use in its scope as they are now. Every problem is reported; any problem
/// means no change set.
///
/// `read` names the notes the text held when it was read: only those are
/// archived when their block is gone, so a note saved since is left alone
/// (`None`: every note the text does not name). A new block that says
/// exactly what an unnamed note in use says is that note, retyped or applied
/// twice: it is neither created again nor is the note archived.
pub fn plan(
    parsed: &Parsed,
    current: &[Memory],
    read: Option<&HashSet<MemoryId>>,
    baseline: &HashMap<MemoryId, u32>,
) -> Result<ChangeSet, Vec<MemoryMarkdownError>> {
    let by_id: HashMap<&MemoryId, &Memory> = current.iter().map(|note| (&note.id, note)).collect();
    let mut errors = Vec::new();
    let mut set = ChangeSet::default();
    let mut named: HashSet<&MemoryId> = HashSet::new();
    for block in &parsed.blocks {
        let cleaned = clean_block(block);
        let Some(id) = &block.id else {
            match cleaned {
                Ok((title, body)) => set.creates.push(Create {
                    line: block.line,
                    title,
                    body,
                    kind: block.kind,
                    pinned: block.pinned,
                }),
                Err(found) => errors.extend(found),
            }
            continue;
        };
        named.insert(id);
        let Some(note) = by_id.get(id) else {
            errors.push(error(
                block.meta_line as usize,
                MemoryMarkdownErrorCode::UnknownNote,
                None,
            ));
            continue;
        };
        let (title, body) = match cleaned {
            Ok(cleaned) => cleaned,
            Err(found) => {
                errors.extend(found);
                continue;
            }
        };
        let update = Update {
            line: block.line,
            id: note.id.clone(),
            revision: block.revision.unwrap_or_default(),
            title: (title != note.title).then_some(title),
            body: (body != note.body.trim()).then_some(body),
            kind: (Some(block.kind) != note.kind).then_some(block.kind),
            pinned: (block.pinned != note.pinned).then_some(block.pinned),
        };
        let changed = update.title.is_some()
            || update.body.is_some()
            || update.kind.is_some()
            || update.pinned.is_some();
        if !changed {
            continue;
        }
        if update.revision != note.revision {
            errors.push(error(
                block.meta_line as usize,
                MemoryMarkdownErrorCode::Stale,
                Some(note.revision.to_string()),
            ));
            continue;
        }
        set.updates.push(update);
    }
    let mut unnamed: Vec<&Memory> = current
        .iter()
        .filter(|note| !named.contains(&note.id))
        .collect();
    let creates = std::mem::take(&mut set.creates);
    for create in creates {
        let hash = crate::model::content_hash(&create.title, &create.body);
        let same = unnamed
            .iter()
            .position(|note| crate::model::content_hash(&note.title, &note.body) == hash);
        let Some(position) = same else {
            set.creates.push(create);
            continue;
        };
        let note = unnamed.remove(position);
        let kind = (Some(create.kind) != note.kind).then_some(create.kind);
        let pinned = (create.pinned != note.pinned).then_some(create.pinned);
        if kind.is_some() || pinned.is_some() {
            set.updates.push(Update {
                line: create.line,
                id: note.id.clone(),
                revision: note.revision,
                title: None,
                body: None,
                kind,
                pinned,
            });
        }
    }
    for note in unnamed {
        if read.is_none_or(|read| read.contains(&note.id)) {
            // A note changed since the text was read (on another device, by
            // an agent) is never archived by a block the person deleted
            // from the older text: the whole apply stops and asks for a
            // reload.
            let revision = baseline.get(&note.id).copied().unwrap_or(note.revision);
            if revision != note.revision {
                errors.push(error(
                    1,
                    MemoryMarkdownErrorCode::Invalid,
                    Some(format!(
                        "\"{}\" changed since you opened the text, so its deleted block was not \
                         archived; copy your change, reload and edit again",
                        note.title
                    )),
                ));
                continue;
            }
            set.archives.push(Archive {
                id: note.id.clone(),
                revision,
                title: note.title.clone(),
            });
        }
    }
    if errors.is_empty() {
        Ok(set)
    } else {
        errors.sort_by_key(|error| error.line);
        Err(errors)
    }
}

/// What the person's client read and agreed to, for one apply.
#[derive(Clone, Copy, Debug, Default)]
pub struct ApplyAs<'a> {
    /// The archive count the person agreed to, echoed from a `Confirm`.
    pub confirm_archive: Option<u32>,
    /// The token of that `Confirm`: the archive applies only to exactly the
    /// notes, revisions and text it was asked for.
    pub confirm_token: Option<&'a str>,
    /// The notes the text held when it was read.
    pub read_ids: Option<&'a [MemoryId]>,
    /// Their revisions then, in the same order as `read_ids`.
    pub read_revisions: Option<&'a [u32]>,
}

/// The token a `Confirm` answer carries: the text and every planned archive
/// (id and revision), so a confirmation of one plan never applies another.
pub fn confirm_token(text: &str, archives: &[Archive]) -> String {
    let mut planned: Vec<(&str, u32)> = archives
        .iter()
        .map(|note| (note.id.as_str(), note.revision))
        .collect();
    planned.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    hasher.update(text.as_bytes());
    hasher.update(b"\0");
    for (id, revision) in planned {
        hasher.update(format!("{id}:{revision}\n").as_bytes());
    }
    hasher.finalize().to_hex()[..32].to_owned()
}

/// Where an applied text goes.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    /// The notes the text shows: the scope, and for a project the projects
    /// merged into it, with equal text shown once (ADR-247).
    pub access: &'a Access,
    /// Where new notes go.
    pub scope_kind: MemoryScopeKind,
    /// Its id (`global`, or the project head's key).
    pub scope_id: &'a str,
}

/// Maps a store refusal inside the apply to a line error; a store failure
/// stays an error.
fn line_error(line: u32, refusal: MemoryError) -> Result<MemoryMarkdownError, MemoryError> {
    let line = line as usize;
    Ok(match refusal {
        MemoryError::Secret(kind) => error(
            line,
            MemoryMarkdownErrorCode::Secret,
            Some(kind.code().to_owned()),
        ),
        MemoryError::Conflict(_) => error(line, MemoryMarkdownErrorCode::Stale, None),
        MemoryError::NotFound(_) => error(line, MemoryMarkdownErrorCode::UnknownNote, None),
        MemoryError::Invalid(message) | MemoryError::Forbidden(message) => {
            error(line, MemoryMarkdownErrorCode::Invalid, Some(message))
        }
        failure @ MemoryError::Store(_) => return Err(failure),
    })
}

impl MemoryStore {
    /// The notes in use that a text of `access` shows: active, global or
    /// project, pinned first, then oldest first.
    pub async fn markdown_notes(&self, access: &Access) -> Result<Vec<Memory>, MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        markdown_notes_in(&mut conn, access).await
    }

    /// Renders one scope's notes in use; answers the text and their ids.
    pub async fn markdown(
        &self,
        header: &Header,
        access: &Access,
    ) -> Result<(String, Vec<MemoryId>), MemoryError> {
        let (text, read) = self.markdown_read(header, access).await?;
        Ok((text, read.into_iter().map(|(id, _)| id).collect()))
    }

    /// [`Self::markdown`] with each note's revision as rendered: the
    /// baseline an apply's archives are checked against.
    pub async fn markdown_read(
        &self,
        header: &Header,
        access: &Access,
    ) -> Result<(String, Vec<(MemoryId, u32)>), MemoryError> {
        let notes = self.markdown_notes(access).await?;
        let read = notes
            .iter()
            .map(|note| (note.id.clone(), note.revision))
            .collect();
        Ok((render(header, &notes), read))
    }

    /// Applies an edited text as the person, all or nothing.
    ///
    /// The text is parsed first; then, in one write transaction, it is
    /// planned against the notes in use as they are now, every title and
    /// body is checked for credentials (patterns and live values), and only
    /// then written. Any problem rolls everything back and answers the
    /// problems by line. Archiving notes whose blocks were deleted needs
    /// `confirm_archive` to equal their number and `confirm_token` to name
    /// exactly this plan (the notes at the revisions read, and this text);
    /// otherwise nothing is written and the answer asks again. A note
    /// changed since `read_revisions` is never archived.
    ///
    /// Archives go first, so a deleted block written again as a new one is
    /// not taken for a duplicate of itself; a new block whose text the scope
    /// already holds is skipped and counted, never saved twice.
    pub async fn apply_markdown(
        &self,
        target: Target<'_>,
        text: &str,
        client: ApplyAs<'_>,
        actor: &Actor,
    ) -> Result<MemoryMarkdownApply, MemoryError> {
        let parsed = match parse(text) {
            Ok(parsed) => parsed,
            Err(errors) => return Ok(MemoryMarkdownApply::Rejected { errors }),
        };
        let read: Option<HashSet<MemoryId>> =
            client.read_ids.map(|ids| ids.iter().cloned().collect());
        let baseline: HashMap<MemoryId, u32> = match (client.read_ids, client.read_revisions) {
            (Some(ids), Some(revisions)) if ids.len() == revisions.len() => ids
                .iter()
                .cloned()
                .zip(revisions.iter().copied())
                .collect(),
            _ => HashMap::new(),
        };
        let mut tx = self.begin_write().await?;
        let current = markdown_notes_in(&mut tx, target.access).await?;
        let set = match plan(&parsed, &current, read.as_ref(), &baseline) {
            Ok(set) => set,
            Err(errors) => return Ok(MemoryMarkdownApply::Rejected { errors }),
        };
        let mut errors = Vec::new();
        let live = tx.live.clone();
        for (line, texts) in set
            .updates
            .iter()
            .map(|update| {
                (
                    update.line,
                    [update.title.as_deref(), update.body.as_deref()],
                )
            })
            .chain(set.creates.iter().map(|create| {
                (
                    create.line,
                    [Some(create.title.as_str()), Some(create.body.as_str())],
                )
            }))
        {
            if let Some(kind) = texts
                .into_iter()
                .flatten()
                .find_map(|text| rein_core::secrets::check(text, live.as_ref()))
            {
                errors.push(error(
                    line as usize,
                    MemoryMarkdownErrorCode::Secret,
                    Some(kind.code().to_owned()),
                ));
            }
        }
        if !errors.is_empty() {
            return Ok(MemoryMarkdownApply::Rejected { errors });
        }
        let archive = u32::try_from(set.archives.len()).unwrap_or(u32::MAX);
        let token = confirm_token(text, &set.archives);
        if archive > 0
            && (client.confirm_archive != Some(archive)
                || client.confirm_token != Some(token.as_str()))
        {
            return Ok(MemoryMarkdownApply::Confirm {
                archive,
                titles: set.archives.iter().map(|note| note.title.clone()).collect(),
                token,
            });
        }
        if set.is_empty() {
            return Ok(MemoryMarkdownApply::Applied {
                updated: 0,
                created: 0,
                archived: 0,
                duplicates: 0,
                ids: Vec::new(),
            });
        }
        let mut ids = Vec::new();
        for note in &set.archives {
            Self::update_in(
                &mut tx,
                &note.id,
                Change {
                    status: Some(MemoryStatus::Archived),
                    ..Change::default()
                },
                actor,
                REASON_REMOVED,
                Some(note.revision),
            )
            .await?;
            ids.push(note.id.clone());
        }
        for update in &set.updates {
            let change = Change {
                title: update.title.clone(),
                body: update.body.clone(),
                kind: update.kind,
                pinned: update.pinned,
                // The person's edit means they stand behind the note.
                accepted: Some(true),
                ..Change::default()
            };
            match Self::update_in(
                &mut tx,
                &update.id,
                change,
                actor,
                REASON_EDITED,
                Some(update.revision),
            )
            .await
            {
                Ok(_) => ids.push(update.id.clone()),
                Err(refusal) => errors.push(line_error(update.line, refusal)?),
            }
        }
        if !errors.is_empty() {
            return Ok(MemoryMarkdownApply::Rejected { errors });
        }
        let mut created = 0;
        let mut duplicates = 0;
        for create in &set.creates {
            let hash = crate::model::content_hash(&create.title, &create.body);
            if live_duplicate(&mut tx, &hash, target.scope_kind, target.scope_id, None)
                .await?
                .is_some()
            {
                duplicates += 1;
                continue;
            }
            let new = NewMemory {
                kind: Some(create.kind),
                scope_kind: target.scope_kind,
                scope_id: target.scope_id.to_owned(),
                title: create.title.clone(),
                body: create.body.clone(),
                details: None,
                tags: Vec::new(),
                origin: MemoryOrigin::UserAuthored,
                status: MemoryStatus::Active,
                pinned: create.pinned,
                accepted: true,
                local_only: false,
                external_ctx: false,
                origin_model: None,
                proposal: None,
                source_harness: None,
                source_thread_id: None,
                source_turn_id: None,
                expires_at: None,
            };
            match Self::insert_in(&mut tx, new, actor, REASON_WRITTEN).await {
                Ok(memory) => {
                    created += 1;
                    ids.push(memory.id);
                }
                Err(refusal) => errors.push(line_error(create.line, refusal)?),
            }
        }
        if !errors.is_empty() {
            errors.sort_by_key(|error| error.line);
            return Ok(MemoryMarkdownApply::Rejected { errors });
        }
        tx.commit().await?;
        Ok(MemoryMarkdownApply::Applied {
            updated: u32::try_from(set.updates.len()).unwrap_or(u32::MAX),
            created,
            archived: archive,
            duplicates,
            ids,
        })
    }
}

/// The notes in use a text of `access` shows, read on `conn` (inside a write
/// transaction for an apply, so the plan sees what it changes).
async fn markdown_notes_in(
    conn: &mut sqlx::SqliteConnection,
    access: &Access,
) -> Result<Vec<Memory>, MemoryError> {
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM memories m WHERE m.status = 'active' \
         AND m.scope_kind IN ('global', 'project')"
    ));
    push_access(&mut builder, access);
    builder.push(" ORDER BY m.pinned DESC, m.created_at ASC, m.id ASC");
    let rows = builder.build().fetch_all(conn).await.map_err(store_error)?;
    rows.iter()
        .map(|row| row_to_memory(row).map(|(memory, _)| memory))
        .collect()
}

#[cfg(test)]
mod tests;
