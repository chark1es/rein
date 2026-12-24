//! Memory as text (ADR-240, text form; WP11).
//!
//! Everything memory keeps can be read, edited, exported and imported as
//! plain text, and the person can see what memory would add to a prompt:
//!
//! - **Edit as Markdown**: one scope (notes about you, or one project) as a
//!   Markdown file. Each `##` block is one note. Applying it is all or
//!   nothing: any stale revision, credential or parse error applies nothing
//!   and answers line-numbered errors. Notes whose blocks were deleted are
//!   archived only after the person confirms the count.
//! - **Export / import**: a zip of `global.md`, `projects/<name>.md` and a
//!   lossless `memory.json`; import also reads Claude Code's auto-memory on
//!   the computer. Imports are suggestions unless "import as mine" is ticked.
//! - **Try a prompt**: what memory would add to the first message of a new
//!   session for a prompt, block by block, and why.
//!
//! Every write goes through the store's write path: credentials refused,
//! exact duplicates skipped, notes the person deleted not brought back.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::memory::{MemoryId, MemoryScope, MemoryScopeInput, MemoryScopeKind, MemoryTier};

/// The largest import file the daemon reads, in bytes, after base64.
pub const MEMORY_IMPORT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// One text-form operation, sent as `MemoryRequest::Text`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MemoryTextAction {
    /// The notes in use in one scope, as Markdown.
    MarkdownGet {
        /// Notes about you, or one project (with the projects merged into it).
        scope: MemoryScopeInput,
    },
    /// Applies edited Markdown to one scope, all or nothing.
    MarkdownApply {
        /// The scope the text was read from.
        scope: MemoryScopeInput,
        /// The whole edited text.
        text: String,
        /// The number of notes the person agreed to archive, echoed from a
        /// [`MemoryMarkdownApply::Confirm`] answer. Absent on the first try.
        #[serde(default)]
        #[ts(optional = nullable)]
        confirm_archive: Option<u32>,
        /// The notes the text held when it was read ([`MemoryMarkdown::ids`]).
        /// Only those can be archived by a deleted block: a note saved since
        /// (by an agent, another device) is not in the text and is left
        /// alone. Absent: every note in use that the text does not name.
        #[serde(default)]
        #[ts(optional = nullable)]
        read_ids: Option<Vec<MemoryId>>,
        /// The token of the [`MemoryMarkdownApply::Confirm`] answer the
        /// person agreed to: the archive applies only to exactly the notes,
        /// revisions and text that answer was for.
        #[serde(default)]
        #[ts(optional = nullable)]
        confirm_token: Option<String>,
        /// The revision of each of `read_ids` when the text was read
        /// ([`MemoryMarkdown::revisions`]), in the same order: a note changed
        /// since is never archived by a deleted block.
        #[serde(default)]
        #[ts(optional = nullable)]
        read_revisions: Option<Vec<u32>>,
    },
    /// Every memory as a zip: `global.md`, `projects/<name>.md` and
    /// `memory.json`.
    Export,
    /// Brings notes in through the write path.
    Import {
        /// Where they come from.
        source: MemoryImportSource,
        /// Save them as the person's own, in use at once. Otherwise they wait
        /// under Suggested.
        #[serde(default)]
        #[ts(optional, as = "Option<bool>")]
        as_mine: bool,
    },
    /// "Try a prompt": what memory would add to the first message of a new
    /// session in a project, and why. Nothing is recorded.
    Preview {
        /// A folder whose project to use.
        #[serde(default)]
        #[ts(optional = nullable)]
        workspace_path: Option<String>,
        /// Or a registered project (`prj_…`).
        #[serde(default)]
        #[ts(optional = nullable)]
        project_id: Option<String>,
        /// The prompt to try.
        prompt: String,
    },
}

impl MemoryTextAction {
    /// The scope a paired device needs: reading is viewing, applying an edit
    /// is an edit of memories (`approve`), and an export or import is a bulk
    /// read or write like the JSON export (`admin`). Importing Claude Code's
    /// auto-memory also reads files on the computer.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Approve, View};
        match self {
            Self::MarkdownGet { .. } | Self::Preview { .. } => View,
            Self::MarkdownApply { .. } => Approve,
            Self::Export | Self::Import { .. } => Admin,
        }
    }

    /// Whether it is answered while Labs → Memory is off: only the export,
    /// like the JSON one.
    pub fn allowed_while_off(&self) -> bool {
        matches!(self, Self::Export)
    }
}

/// Where imported notes come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryImportSource {
    /// A file the person picked: a rein export (`.zip`), its `memory.json`,
    /// or one Markdown file in the text form.
    File {
        /// The file's name, which says what it is.
        name: String,
        /// Its bytes, base64.
        data_base64: String,
    },
    /// Claude Code's auto-memory on this computer
    /// (`~/.claude/projects/*/memory/*.md`): `user` notes become
    /// preferences about you, `feedback` conventions, `project` and
    /// `reference` facts of the project the folder belongs to.
    ClaudeCode,
}

/// The answer to a text-form operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryTextOutcome {
    /// One scope as Markdown.
    Markdown {
        /// The text and what it covers.
        doc: MemoryMarkdown,
    },
    /// What applying the text did, or why it did nothing.
    Applied {
        /// The result.
        result: MemoryMarkdownApply,
    },
    /// The export zip.
    Export {
        /// The file.
        file: MemoryExportFile,
    },
    /// What an import did.
    Imported {
        /// Counts.
        report: MemoryImportReport,
    },
    /// What memory would add to a prompt.
    Preview {
        /// The preview.
        preview: MemoryPreview,
    },
}

/// One scope as Markdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryMarkdown {
    /// The scope, with a name the UI can show.
    pub scope: MemoryScope,
    /// The text.
    pub text: String,
    /// How many notes it holds.
    pub notes: u32,
    /// Their ids, in order: send them back as `read_ids` with the edit.
    pub ids: Vec<MemoryId>,
    /// Their revisions, in the same order: send them back as
    /// `read_revisions`.
    #[serde(default)]
    pub revisions: Vec<u32>,
}

/// What applying edited Markdown did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MemoryMarkdownApply {
    /// Everything was applied in one transaction.
    Applied {
        /// Notes changed.
        updated: u32,
        /// New notes.
        created: u32,
        /// Notes archived because their block was deleted.
        archived: u32,
        /// New blocks whose text a note in the scope already holds: not
        /// saved twice.
        duplicates: u32,
        /// Every note created, changed or archived.
        ids: Vec<MemoryId>,
    },
    /// Nothing was applied: deleting blocks archives these notes. Send the
    /// same text again with `confirm_archive` set to `archive` and
    /// `confirm_token` set to `token`.
    Confirm {
        /// How many notes would be archived.
        archive: u32,
        /// Their titles, for the question.
        titles: Vec<String>,
        /// Names exactly this plan (the notes, their revisions and the
        /// text); echo it as `confirm_token`.
        #[serde(default)]
        token: String,
    },
    /// Nothing was applied.
    Rejected {
        /// What is wrong, by line.
        errors: Vec<MemoryMarkdownError>,
    },
}

/// One problem in edited Markdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryMarkdownError {
    /// The line, from 1.
    pub line: u32,
    /// What is wrong.
    pub code: MemoryMarkdownErrorCode,
    /// A value the message names: the token not understood, the current
    /// revision of a stale note, the kind of credential (its code, never
    /// the value).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub detail: Option<String>,
    /// The same in English, for logs and older clients.
    pub message: String,
}

/// What is wrong with a line of edited Markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryMarkdownErrorCode {
    /// Text before the first `##` note that is not the title or a comment.
    TextBeforeFirstNote,
    /// A note has no `<!-- … -->` line under its title.
    MissingMeta,
    /// A `<!--` that does not close on the same line.
    UnclosedComment,
    /// A word in the note's comment line that is not `id=`, `rev=`,
    /// `kind=` or `pinned`, or one given twice.
    BadMeta,
    /// No `kind=`, or one that is not preference, convention, fact or
    /// lesson.
    BadKind,
    /// `id=` without `rev=`, `rev=` without `id=`, or a revision that is
    /// not a number.
    BadRevision,
    /// The same `id=` in two blocks.
    DuplicateId,
    /// An `id=` that is not a note in use in this scope.
    UnknownNote,
    /// The note changed since the text was read (`detail`: its revision now).
    Stale,
    /// The title or note looks like it holds a credential (`detail`: the
    /// kind's code).
    Secret,
    /// An empty title.
    EmptyTitle,
    /// A title over 120 characters.
    TitleTooLong,
    /// A note over 4 KiB.
    BodyTooLong,
    /// Anything else the store refused (`message` says what).
    Invalid,
}

/// The export zip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryExportFile {
    /// A file name to save it under.
    pub name: String,
    /// The zip's bytes, base64.
    pub data_base64: String,
    /// How many notes it holds.
    pub notes: u32,
}

/// What an import did. Every note is counted once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryImportReport {
    /// Notes saved (as suggestions unless imported as the person's own).
    pub imported: u32,
    /// Whether they were saved as the person's own.
    pub as_mine: bool,
    /// Notes whose text the scope already holds.
    pub duplicates: u32,
    /// Notes the person deleted here before: not brought back.
    pub deleted: u32,
    /// Notes refused because they look like they hold a credential.
    pub secrets: u32,
    /// Notes that could not be used: no title, too long, a project this
    /// computer does not know, an unreadable file, or a pending change to
    /// another note.
    pub skipped: u32,
    /// The notes saved.
    pub ids: Vec<MemoryId>,
}

/// Why nothing at all would be added to a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPreviewSkip {
    /// Labs → Memory is off.
    MemoryOff,
    /// "Send relevant memories with each turn" is off: agents see memory
    /// only through the tools.
    AutomaticOff,
    /// Memory is off for this project.
    ProjectExcluded,
    /// The folder's project could not be established.
    NoProject,
}

/// What memory would add to the first message of a new session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryPreview {
    /// Why nothing would be added at all; absent when the tiers below say
    /// what would be.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub skipped: Option<MemoryPreviewSkip>,
    /// The project's name, when one was resolved.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub project: Option<String>,
    /// Whether the prompt is a `/` command, which never gets the relevant
    /// tier.
    pub slash_command: bool,
    /// Core notes: pinned, written or accepted by you.
    pub core: Vec<MemoryPreviewItem>,
    /// The title index: other project notes by title.
    pub index: Vec<MemoryPreviewItem>,
    /// Notes that match the prompt and passed the gate.
    pub relevant: Vec<MemoryPreviewItem>,
    /// Notes that matched but are not sent: the budget was full, or they
    /// are already in core.
    pub left_out: Vec<MemoryPreviewItem>,
    /// The blocks exactly as the harness would receive them, in order.
    pub text: String,
    /// Estimated tokens of `text`.
    pub tokens: u32,
}

/// One note in a preview.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryPreviewItem {
    /// The note.
    pub id: MemoryId,
    /// Its handle, as the agent sees it.
    pub handle: String,
    /// Its title.
    pub title: String,
    /// About you, or the project.
    pub scope: MemoryScopeKind,
    /// The tier it goes in (core, index or relevant).
    pub tier: MemoryTier,
    /// What its entry costs.
    pub tokens: u32,
    /// Why it was picked, as the thread's Memory panel says it:
    /// `pinned`, `written by you`, `anchor: path src/a.rs`,
    /// `keyword: busy, locked`, `scope: project`; for a note left out,
    /// `budget` or `in core`.
    pub reasons: Vec<String>,
    /// Its retrieval score (relevant and left-out notes only).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub score: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_round_trip_with_an_action_tag() {
        let action = MemoryTextAction::MarkdownApply {
            scope: MemoryScopeInput::Global,
            text: "## a\n<!-- kind=fact -->\n".into(),
            confirm_archive: Some(2),
            read_ids: Some(vec![MemoryId::new("mem_1")]),
            confirm_token: Some("t0".into()),
            read_revisions: Some(vec![3]),
        };
        let value = serde_json::to_value(&action).unwrap();
        assert_eq!(value["action"], "markdown_apply");
        assert_eq!(value["scope"]["kind"], "global");
        assert_eq!(
            serde_json::from_value::<MemoryTextAction>(value).unwrap(),
            action
        );
        let import: MemoryTextAction = serde_json::from_value(serde_json::json!({
            "action": "import", "source": {"kind": "claude_code"}
        }))
        .unwrap();
        assert_eq!(
            import,
            MemoryTextAction::Import {
                source: MemoryImportSource::ClaudeCode,
                as_mine: false
            }
        );
    }

    #[test]
    fn reading_is_viewing_applying_is_approving_and_bulk_is_admin() {
        use crate::connect::PairScope;
        let get = MemoryTextAction::MarkdownGet {
            scope: MemoryScopeInput::Global,
        };
        assert_eq!(get.required_scope(), PairScope::View);
        assert_eq!(
            MemoryTextAction::Preview {
                workspace_path: None,
                project_id: None,
                prompt: "x".into()
            }
            .required_scope(),
            PairScope::View
        );
        assert_eq!(
            MemoryTextAction::MarkdownApply {
                scope: MemoryScopeInput::Global,
                text: String::new(),
                confirm_archive: None,
                read_ids: None,
                confirm_token: None,
                read_revisions: None,
            }
            .required_scope(),
            PairScope::Approve
        );
        assert_eq!(MemoryTextAction::Export.required_scope(), PairScope::Admin);
        assert_eq!(
            MemoryTextAction::Import {
                source: MemoryImportSource::ClaudeCode,
                as_mine: true
            }
            .required_scope(),
            PairScope::Admin
        );
        assert!(MemoryTextAction::Export.allowed_while_off());
        assert!(!get.allowed_while_off());
    }
}
