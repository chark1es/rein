//! Importing notes (ADR-240, text form).
//!
//! Notes come from a rein export (its lossless `memory.json`, or a Markdown
//! file in the text form) or from Claude Code's auto-memory files. Every one
//! goes through the store's write path in one transaction: credentials are
//! refused and counted, a note whose text the scope already holds is skipped,
//! and a note the person deleted from that scope is not brought back. They
//! land as suggestions unless the person imports them as their own.

use rein_protocol::memory_text::MemoryImportReport;
use rein_protocol::{
    HarnessKind, Memory, MemoryExport, MemoryKind, MemoryOrigin, MemoryProposal, MemoryScopeKind,
    MemoryStatus,
};

use crate::store::{NewMemory, store_error, tombstoned};
use crate::{Actor, MemoryError, MemoryStore};

/// The revision-log reason of a note imported from a file.
pub const REASON_FILE: &str = "imported from a file";
/// The revision-log reason of a note imported from Claude Code.
pub const REASON_CLAUDE: &str = "imported from Claude Code";

/// What state an imported note had where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    /// In use.
    Active,
    /// Waiting for review there too: it stays a suggestion.
    Suggested,
    /// Archived or replaced: kept archived, and only when imported as the
    /// person's own.
    Archived,
}

/// One note to import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportItem {
    /// Global or project.
    pub scope_kind: MemoryScopeKind,
    /// `global` or the project key.
    pub scope_id: String,
    /// Kind.
    pub kind: MemoryKind,
    /// Title, as found.
    pub title: String,
    /// Body, as found.
    pub body: String,
    /// Tags.
    pub tags: Vec<String>,
    /// Pinned (kept only for the person's own notes).
    pub pinned: bool,
    /// This computer only.
    pub local_only: bool,
    /// Its state where it came from.
    pub state: ItemState,
    /// The harness that wrote it, when known.
    pub source_harness: Option<HarnessKind>,
}

/// Where an import came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFrom {
    /// A file the person picked.
    File,
    /// Claude Code's auto-memory.
    ClaudeCode,
}

impl ImportFrom {
    fn reason(self) -> &'static str {
        match self {
            Self::File => REASON_FILE,
            Self::ClaudeCode => REASON_CLAUDE,
        }
    }
}

/// The notes of a rein export's `memory.json`. Thread notes and pending
/// changes to other notes are not notes of their own: they are counted as
/// skipped (the second value).
pub fn from_export(export: &MemoryExport) -> (Vec<ImportItem>, u32) {
    let mut items = Vec::new();
    let mut skipped = 0;
    for memory in &export.memories {
        match from_memory(memory) {
            Some(item) => items.push(item),
            None => skipped += 1,
        }
    }
    (items, skipped)
}

fn from_memory(memory: &Memory) -> Option<ImportItem> {
    if matches!(
        memory.proposal,
        Some(MemoryProposal::Update { .. } | MemoryProposal::Forget { .. })
    ) {
        return None;
    }
    let kind = memory.kind?;
    // The machine scope became global + this computer only (ADR-240).
    let (scope_kind, scope_id, local_only) = match memory.scope.kind {
        MemoryScopeKind::Global => (
            MemoryScopeKind::Global,
            "global".to_owned(),
            memory.local_only,
        ),
        MemoryScopeKind::Project => (
            MemoryScopeKind::Project,
            memory.scope.id.clone(),
            memory.local_only,
        ),
        MemoryScopeKind::Machine => (MemoryScopeKind::Global, "global".to_owned(), true),
        MemoryScopeKind::Thread => return None,
    };
    let state = match memory.status {
        MemoryStatus::Active => ItemState::Active,
        MemoryStatus::Suggested => ItemState::Suggested,
        MemoryStatus::Archived | MemoryStatus::Superseded => ItemState::Archived,
    };
    Some(ImportItem {
        scope_kind,
        scope_id,
        kind,
        title: memory.title.clone(),
        body: memory.body.clone(),
        tags: memory.tags.clone(),
        pinned: memory.pinned,
        local_only,
        state,
        source_harness: memory.source_harness,
    })
}

/// The notes of one Markdown file in the text form. The file's header names
/// its scope; a file that names none gives no notes. Ids and revisions in it
/// are ignored: every block is a new note here.
pub fn from_markdown(
    text: &str,
) -> Result<Vec<ImportItem>, Vec<rein_protocol::MemoryMarkdownError>> {
    let parsed = crate::markdown::parse(text)?;
    let Some((scope_kind, scope_id)) = parsed.scope else {
        return Ok(Vec::new());
    };
    Ok(parsed
        .blocks
        .into_iter()
        .map(|block| ImportItem {
            scope_kind,
            scope_id: scope_id.clone(),
            kind: block.kind,
            title: block.title,
            body: block.body,
            tags: Vec::new(),
            pinned: block.pinned,
            local_only: false,
            state: ItemState::Active,
            source_harness: None,
        })
        .collect())
}

/// What Claude Code's auto-memory type a file has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeType {
    /// About the person: a preference, kept as a note about you.
    User,
    /// How the person wants the agent to work: a convention of the project.
    Feedback,
    /// About the project: a fact.
    Project,
    /// A pointer to something outside: a fact of the project.
    Reference,
}

impl ClaudeType {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user" => Self::User,
            "feedback" => Self::Feedback,
            "project" => Self::Project,
            "reference" => Self::Reference,
            _ => return None,
        })
    }

    /// The kind it becomes: user → preference, feedback → convention,
    /// project and reference → fact.
    pub fn kind(self) -> MemoryKind {
        match self {
            Self::User => MemoryKind::Preference,
            Self::Feedback => MemoryKind::Convention,
            Self::Project | Self::Reference => MemoryKind::Fact,
        }
    }

    /// Whether it is about the person (global) rather than the folder's
    /// project.
    pub fn is_global(self) -> bool {
        self == Self::User
    }
}

/// One Claude Code auto-memory file, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeNote {
    /// Its type.
    pub kind: ClaudeType,
    /// A title: its description, else its name.
    pub title: String,
    /// Its text (with the full description first when the title had to be
    /// shortened).
    pub body: String,
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let quoted = value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')));
    if quoted {
        value[1..value.len() - 1]
            .replace("\\\"", "\"")
            .replace("''", "'")
    } else {
        value.to_owned()
    }
}

/// Cuts a title to the store's limit at a word, with an ellipsis.
fn shorten(title: &str) -> (String, bool) {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let max = rein_protocol::memory::MEMORY_TITLE_MAX_CHARS;
    if title.chars().count() <= max {
        return (title, false);
    }
    let cut: String = title.chars().take(max - 1).collect();
    let cut = match cut.rfind(' ') {
        Some(space) if space > max / 2 => cut[..space].to_owned(),
        _ => cut,
    };
    (format!("{}…", cut.trim_end()), true)
}

/// Reads one Claude Code auto-memory file: YAML front matter with `name`,
/// `description` and `type` (top level or under `metadata:`), then the
/// note. A file with no recognised type (Claude's `MEMORY.md` index, for
/// one) is not a note.
pub fn parse_claude(text: &str) -> Option<ClaudeNote> {
    let text = text.replace("\r\n", "\n");
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let front = &rest[..end];
    let body = rest[end + 4..]
        .strip_prefix('\n')
        .unwrap_or(&rest[end + 4..])
        .trim();
    let mut name = None;
    let mut description = None;
    let mut kind = None;
    for line in front.lines() {
        let nested = line.starts_with(' ') || line.starts_with('\t');
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        match key.trim() {
            "name" if !nested => name = Some(unquote(value)),
            "description" if !nested => description = Some(unquote(value)),
            "type" => kind = kind.or_else(|| ClaudeType::parse(&unquote(value))),
            _ => {}
        }
    }
    let kind = kind?;
    let description = description.filter(|value| !value.trim().is_empty());
    let source = description.clone().or_else(|| {
        name.filter(|value| !value.trim().is_empty())
            .map(|value| value.replace(['-', '_'], " "))
    })?;
    let (title, shortened) = shorten(&source);
    let body = match (shortened, description) {
        (true, Some(description)) if !body.is_empty() => {
            format!("{}\n\n{body}", description.trim())
        }
        (true, Some(description)) => description.trim().to_owned(),
        _ => body.to_owned(),
    };
    Some(ClaudeNote { kind, title, body })
}

/// The folder name Claude Code keeps a working directory's memory under:
/// every character that is not an ASCII letter or digit becomes `-`.
pub fn claude_folder_name(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

impl MemoryStore {
    /// Imports notes in one write transaction. `skipped` counts notes the
    /// caller could not use (unreadable, an unknown project) and is added
    /// to the report.
    ///
    /// As the person's own, a note in use is saved active and accepted, an
    /// archived one archived; a suggestion stays a suggestion. Otherwise
    /// every note in use is a suggestion (`Create`) and archived ones are
    /// skipped.
    pub async fn import_notes(
        &self,
        items: Vec<ImportItem>,
        as_mine: bool,
        from: ImportFrom,
        skipped: u32,
    ) -> Result<MemoryImportReport, MemoryError> {
        let mut report = MemoryImportReport {
            as_mine,
            skipped,
            ..MemoryImportReport::default()
        };
        if items.is_empty() {
            return Ok(report);
        }
        let actor = Actor::User;
        let mut tx = self.begin_write().await?;
        for item in items {
            if !matches!(
                item.scope_kind,
                MemoryScopeKind::Global | MemoryScopeKind::Project
            ) || item.scope_id.trim().is_empty()
            {
                report.skipped += 1;
                continue;
            }
            let status = match (as_mine, item.state) {
                (true, ItemState::Active) => MemoryStatus::Active,
                (true, ItemState::Archived) => MemoryStatus::Archived,
                (_, ItemState::Suggested) | (false, ItemState::Active) => MemoryStatus::Suggested,
                (false, ItemState::Archived) => {
                    report.skipped += 1;
                    continue;
                }
            };
            let clean = match crate::model::clean_content(&item.title, &item.body, &item.tags) {
                Ok(clean) => clean,
                Err(MemoryError::Secret(_)) => {
                    report.secrets += 1;
                    continue;
                }
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            let live = tx.live.clone();
            let holds_live = [clean.title.as_str(), clean.body.as_str()]
                .into_iter()
                .chain(clean.tags.iter().map(String::as_str))
                .any(|text| rein_core::secrets::check(text, live.as_ref()).is_some());
            if holds_live {
                report.secrets += 1;
                continue;
            }
            let hash = crate::model::content_hash(&clean.title, &clean.body);
            if tombstoned(&mut tx, &hash, item.scope_kind, &item.scope_id).await? {
                report.deleted += 1;
                continue;
            }
            // Any note with this text in the scope, in any state: importing
            // the same file twice changes nothing.
            let held: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM memories WHERE content_hash = ? AND scope_kind = ? \
                 AND scope_id = ? LIMIT 1",
            )
            .bind(&hash)
            .bind(item.scope_kind.as_str())
            .bind(&item.scope_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_error)?;
            if held.is_some() {
                report.duplicates += 1;
                continue;
            }
            let mine = status != MemoryStatus::Suggested;
            let new = NewMemory {
                kind: Some(item.kind),
                scope_kind: item.scope_kind,
                scope_id: item.scope_id,
                title: clean.title,
                body: clean.body,
                details: None,
                tags: clean.tags,
                origin: if mine {
                    MemoryOrigin::UserAuthored
                } else {
                    MemoryOrigin::Inferred
                },
                status,
                pinned: mine && item.pinned,
                accepted: mine,
                local_only: item.local_only,
                external_ctx: false,
                origin_model: None,
                proposal: (!mine).then_some(MemoryProposal::Create),
                source_harness: if mine { None } else { item.source_harness },
                source_thread_id: None,
                source_turn_id: None,
                expires_at: None,
            };
            match Self::insert_in(&mut tx, new, &actor, from.reason()).await {
                Ok(memory) => {
                    report.imported += 1;
                    report.ids.push(memory.id);
                }
                Err(MemoryError::Secret(_)) => report.secrets += 1,
                Err(MemoryError::Invalid(_)) => report.skipped += 1,
                Err(failure) => return Err(failure),
            }
        }
        if report.imported > 0 {
            tx.commit().await?;
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests;
