//! Memory as text (ADR-240, text form): Edit as Markdown, the export zip,
//! imports, and Try a prompt.
//!
//! Every write goes through the store's write path (`apply_markdown`,
//! `import_notes`): credentials refused, duplicates skipped, notes the person
//! deleted not brought back. Try a prompt runs the same retrieval, gate,
//! assembly and slot rendering a turn's first message gets, for a thread
//! that has received nothing yet, and records nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use rein_memory::import::{ImportFrom, ImportItem, ItemState};
use rein_memory::markdown::{ApplyAs, Header, Target};
use rein_memory::retrieve::{QueryContext, assemble, retrieve};
use rein_memory::{Access, Actor, MemoryError, ScopeSet};
use rein_protocol::memory_text::{
    MEMORY_IMPORT_MAX_BYTES, MemoryExportFile, MemoryImportReport, MemoryImportSource,
    MemoryMarkdown, MemoryMarkdownApply, MemoryPreview, MemoryPreviewItem, MemoryPreviewSkip,
    MemoryTextAction, MemoryTextOutcome,
};
use rein_protocol::{
    HarnessKind, Memory, MemoryChangeReason, MemoryFilter, MemoryId, MemoryScope, MemoryScopeInput,
    MemoryScopeKind, MemoryStatus, MemoryTier, ProtoError, ProtoErrorCode, ThreadId,
};

use super::{MemoryService, proto, workspace_scope};
use crate::memory::inject::{FinishInput, MemoryContextRequest, finish};

/// The thread id a preview's withdrawal lookup reads: no real thread has it,
/// so a preview is a new session's first message, which owes nothing.
const PREVIEW_THREAD: &str = "preview:try-a-prompt";
/// Most files an import reads (a zip's entries, Claude's memory files).
const IMPORT_MAX_FILES: usize = 2_000;
/// Largest single file an import reads, uncompressed.
const IMPORT_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Largest Claude Code memory file read; a longer one is not a note.
const CLAUDE_MAX_FILE_BYTES: u64 = 64 * 1024;

fn invalid(message: &str) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::InvalidRequest, message)
}

fn refused(message: String) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::InvalidRequest, message)
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// A file name from a project's name: letters, digits, `-`, `_` and `.`.
fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = stem.trim_matches(|c| c == '-' || c == '.').to_owned();
    if stem.is_empty() {
        "project".into()
    } else {
        stem.chars().take(80).collect()
    }
}

impl MemoryService {
    /// Answers one text-form action.
    pub async fn text(&self, action: MemoryTextAction) -> Result<MemoryTextOutcome, ProtoError> {
        match action {
            MemoryTextAction::MarkdownGet { scope } => self
                .markdown_get(&scope)
                .await
                .map(|doc| MemoryTextOutcome::Markdown { doc }),
            MemoryTextAction::MarkdownApply {
                scope,
                text,
                confirm_archive,
                read_ids,
                confirm_token,
                read_revisions,
            } => self
                .markdown_apply(
                    &scope,
                    &text,
                    ApplyAs {
                        confirm_archive,
                        confirm_token: confirm_token.as_deref(),
                        read_ids: read_ids.as_deref(),
                        read_revisions: read_revisions.as_deref(),
                    },
                )
                .await
                .map(|result| MemoryTextOutcome::Applied { result }),
            MemoryTextAction::Export => self
                .export_zip()
                .await
                .map(|file| MemoryTextOutcome::Export { file }),
            MemoryTextAction::Import { source, as_mine } => self
                .import(source, as_mine)
                .await
                .map(|report| MemoryTextOutcome::Imported { report }),
            MemoryTextAction::Preview {
                workspace_path,
                project_id,
                prompt,
            } => self
                .preview(workspace_path, project_id, prompt)
                .await
                .map(|preview| MemoryTextOutcome::Preview { preview }),
        }
    }

    /// Whether rein-launched Claude Code sessions run without Claude's own
    /// auto-memory (DESIGN DL-20, VT-11): memory is on and the person chose
    /// rein memory instead.
    pub fn replaces_claude_auto_memory(&self) -> bool {
        let settings = self.settings.get();
        settings.enabled && settings.replace_claude_auto_memory == Some(true)
    }

    // ----- Edit as Markdown ---------------------------------------------------

    /// One scope's header, what its text shows, and where new notes go. A
    /// project's text shows the projects merged into it too (ADR-247); new
    /// notes go to the alias head.
    async fn markdown_scope(
        &self,
        input: &MemoryScopeInput,
    ) -> Result<(Header, Access), MemoryError> {
        let (kind, key) = self.resolve_scope_input(input).await?;
        if kind == MemoryScopeKind::Global {
            return Ok((
                Header::global(),
                Access::Scoped(ScopeSet {
                    global: true,
                    ..ScopeSet::default()
                }),
            ));
        }
        let set = self.resolver.scope_set(&key, false).await?;
        let head = set.project.clone().unwrap_or(key);
        let label = self
            .store
            .project(&head)
            .await?
            .map(|row| row.display_name)
            .unwrap_or_default();
        Ok((Header::project(head, label), Access::Scoped(set)))
    }

    /// One scope's notes in use, as Markdown.
    pub async fn markdown_get(
        &self,
        scope: &MemoryScopeInput,
    ) -> Result<MemoryMarkdown, ProtoError> {
        self.require_on()?;
        let (header, access) = self.markdown_scope(scope).await.map_err(proto)?;
        let (text, read) = self
            .store
            .markdown_read(&header, &access)
            .await
            .map_err(proto)?;
        let (ids, revisions): (Vec<MemoryId>, Vec<u32>) = read.into_iter().unzip();
        Ok(MemoryMarkdown {
            scope: MemoryScope {
                kind: header.scope_kind,
                id: header.scope_id,
                label: header.label,
            },
            text,
            notes: count(ids.len()),
            ids,
            revisions,
        })
    }

    /// Applies edited Markdown as the person, all or nothing.
    pub async fn markdown_apply(
        &self,
        scope: &MemoryScopeInput,
        text: &str,
        client: ApplyAs<'_>,
    ) -> Result<MemoryMarkdownApply, ProtoError> {
        self.require_on()?;
        if text.len() > MEMORY_IMPORT_MAX_BYTES {
            return Err(invalid("that text is too long to be one scope's memory"));
        }
        let (header, access) = self.markdown_scope(scope).await.map_err(proto)?;
        let result = self
            .store
            .apply_markdown(
                Target {
                    access: &access,
                    scope_kind: header.scope_kind,
                    scope_id: &header.scope_id,
                },
                text,
                client,
                &Actor::User,
            )
            .await
            .map_err(proto)?;
        if let MemoryMarkdownApply::Applied { ids, .. } = &result
            && !ids.is_empty()
        {
            self.emit(ids.clone(), MemoryChangeReason::Updated, None);
        }
        Ok(result)
    }

    // ----- export -------------------------------------------------------------

    /// Every memory as a zip: `memory.json` (every memory and revision, as
    /// the JSON export), `global.md` and one `projects/<name>.md` per
    /// project with notes in use, in the text form.
    pub async fn export_zip(&self) -> Result<MemoryExportFile, ProtoError> {
        let export = self.export().await?;
        let json = serde_json::to_vec_pretty(&export)
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?;
        let mut files: Vec<(String, Vec<u8>)> = vec![("memory.json".into(), json)];
        let global = Access::Scoped(ScopeSet {
            global: true,
            ..ScopeSet::default()
        });
        let (text, ids) = self
            .store
            .markdown(&Header::global(), &global)
            .await
            .map_err(proto)?;
        if !ids.is_empty() {
            files.push(("global.md".into(), text.into_bytes()));
        }
        let names: HashMap<String, String> = self
            .store
            .projects()
            .await
            .map_err(proto)?
            .into_iter()
            .map(|(row, _)| (row.key, row.display_name))
            .collect();
        // Each project's own notes, not its aliases': a merged project has
        // its own file, so no note is in two.
        let keys: BTreeSet<String> = export
            .memories
            .iter()
            .filter(|memory| {
                memory.scope.kind == MemoryScopeKind::Project
                    && memory.status == MemoryStatus::Active
            })
            .map(|memory| memory.scope.id.clone())
            .collect();
        let mut used: HashSet<String> = HashSet::new();
        for key in keys {
            let label = names.get(&key).cloned().unwrap_or_default();
            let access = Access::Scoped(ScopeSet {
                project: Some(key.clone()),
                ..ScopeSet::default()
            });
            let (text, ids) = self
                .store
                .markdown(&Header::project(key.clone(), label.clone()), &access)
                .await
                .map_err(proto)?;
            if ids.is_empty() {
                continue;
            }
            let mut stem = file_stem(if label.is_empty() { &key } else { &label });
            if !used.insert(stem.clone()) {
                let short: String = key
                    .rsplit(':')
                    .next()
                    .unwrap_or(&key)
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(8)
                    .collect();
                stem = format!("{stem}-{short}");
                let mut n = 2;
                while !used.insert(stem.clone()) {
                    stem = format!("{stem}-{n}");
                    n += 1;
                }
            }
            files.push((format!("projects/{stem}.md"), text.into_bytes()));
        }
        let notes = count(export.memories.len());
        let bytes = tokio::task::spawn_blocking(move || zip_files(files))
            .await
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error))?;
        Ok(MemoryExportFile {
            name: format!("rein-memory-{}.zip", export.exported_at.format("%Y-%m-%d")),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            notes,
        })
    }

    // ----- import ---------------------------------------------------------------

    /// Imports a file the person picked, or Claude Code's auto-memory on this
    /// computer.
    pub async fn import(
        &self,
        source: MemoryImportSource,
        as_mine: bool,
    ) -> Result<MemoryImportReport, ProtoError> {
        self.require_on()?;
        let report = match source {
            MemoryImportSource::File { name, data_base64 } => {
                if data_base64.len() > MEMORY_IMPORT_MAX_BYTES / 3 * 4 + 4 {
                    return Err(invalid("that file is too large to import"));
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_base64.as_bytes())
                    .map_err(|_| invalid("that file did not arrive whole; pick it again"))?;
                let (items, skipped) =
                    tokio::task::spawn_blocking(move || read_file(&name, &bytes))
                        .await
                        .map_err(|error| {
                            ProtoError::plain(ProtoErrorCode::Internal, error.to_string())
                        })?
                        .map_err(refused)?;
                let (items, unknown) = self.known_projects(items).await;
                self.store
                    .import_notes(items, as_mine, ImportFrom::File, skipped + unknown)
                    .await
                    .map_err(proto)?
            }
            MemoryImportSource::ClaudeCode => {
                let Some(home) = claude_home() else {
                    return Err(invalid(
                        "rein could not find Claude Code's folder on this computer",
                    ));
                };
                return self.import_claude_memory_from(&home, as_mine).await;
            }
        };
        if !report.ids.is_empty() {
            self.emit(report.ids.clone(), MemoryChangeReason::Created, None);
        }
        Ok(report)
    }

    /// Keeps global notes, repository notes (a `git:` key names the same
    /// repository on every computer, so its notes are there when a thread
    /// opens it), and notes of a folder this computer's memory has seen. A
    /// folder key from another computer names nothing here: those are
    /// counted.
    async fn known_projects(&self, items: Vec<ImportItem>) -> (Vec<ImportItem>, u32) {
        let mut known: HashMap<String, bool> = HashMap::new();
        let mut kept = Vec::with_capacity(items.len());
        let mut unknown = 0;
        for item in items {
            if item.scope_kind == MemoryScopeKind::Project && !item.scope_id.starts_with("git:") {
                let seen = match known.get(&item.scope_id) {
                    Some(seen) => *seen,
                    None => {
                        let seen = matches!(self.store.project(&item.scope_id).await, Ok(Some(_)))
                            || matches!(self.store.project_alias_set(&item.scope_id).await, Ok((head, _)) if head != item.scope_id);
                        known.insert(item.scope_id.clone(), seen);
                        seen
                    }
                };
                if !seen {
                    unknown += 1;
                    continue;
                }
            }
            kept.push(item);
        }
        (kept, unknown)
    }

    /// Imports Claude Code's auto-memory from `claude_home`
    /// (`<home>/projects/<folder>/memory/*.md`): `user` notes become notes
    /// about you; the others belong to the project of the folder Claude
    /// keeps them for, which is found among the folders rein knows (threads,
    /// the sidebar's projects, memory's projects). Notes of a folder rein
    /// does not know are counted as skipped.
    #[doc(hidden)]
    pub async fn import_claude_memory_from(
        &self,
        claude_home: &Path,
        as_mine: bool,
    ) -> Result<MemoryImportReport, ProtoError> {
        self.require_on()?;
        let root = claude_home.join("projects");
        let files = tokio::task::spawn_blocking(move || read_claude_files(&root))
            .await
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?;
        // The folders rein knows, by the name Claude gives their memory.
        let mut paths: Vec<String> = self.manager.workspace_paths().await;
        if let Some(projects) = &self.projects {
            paths.extend(
                projects
                    .list()
                    .await
                    .into_iter()
                    .map(|project| project.path),
            );
        }
        if let Ok(rows) = self.store.projects().await {
            paths.extend(rows.into_iter().map(|(row, _)| row.last_path));
        }
        let mut by_folder: HashMap<String, String> = HashMap::new();
        for path in paths {
            if path.is_empty() {
                continue;
            }
            by_folder
                .entry(rein_memory::import::claude_folder_name(&path))
                .or_insert(path);
        }
        let mut keys: HashMap<String, Option<String>> = HashMap::new();
        let mut items = Vec::new();
        let mut skipped = files.unreadable;
        for (folder, note) in files.notes {
            let (scope_kind, scope_id) = if note.kind.is_global() {
                (MemoryScopeKind::Global, "global".to_owned())
            } else {
                let key = match keys.get(&folder) {
                    Some(key) => key.clone(),
                    None => {
                        let key = match by_folder.get(&folder) {
                            Some(path) => self
                                .workspace_project(path)
                                .await
                                .map(|identity| identity.key.clone()),
                            None => None,
                        };
                        keys.insert(folder.clone(), key.clone());
                        key
                    }
                };
                match key {
                    Some(key) => (MemoryScopeKind::Project, key),
                    None => {
                        skipped += 1;
                        continue;
                    }
                }
            };
            items.push(ImportItem {
                scope_kind,
                scope_id,
                kind: note.kind.kind(),
                title: note.title,
                body: note.body,
                tags: Vec::new(),
                pinned: false,
                local_only: false,
                state: ItemState::Active,
                source_harness: Some(HarnessKind::ClaudeCode),
            });
        }
        let report = self
            .store
            .import_notes(items, as_mine, ImportFrom::ClaudeCode, skipped)
            .await
            .map_err(proto)?;
        if !report.ids.is_empty() {
            self.emit(report.ids.clone(), MemoryChangeReason::Created, None);
        }
        Ok(report)
    }

    // ----- Try a prompt ---------------------------------------------------------

    /// What memory would add to the first message of a new session in a
    /// project, for `prompt`, and why. It runs the same steps a turn does
    /// (core candidates, retrieval in Inject mode with the gate, assembly
    /// within the budgets, the title index, the secret check before a note
    /// reaches a model) and records nothing: no injection row, no session
    /// dedupe set.
    pub async fn preview(
        &self,
        workspace_path: Option<String>,
        project_id: Option<String>,
        prompt: String,
    ) -> Result<MemoryPreview, ProtoError> {
        let slash_command = prompt.trim_start().starts_with('/');
        let skipped = |skip: MemoryPreviewSkip, project: Option<String>| MemoryPreview {
            skipped: Some(skip),
            project,
            slash_command,
            core: Vec::new(),
            index: Vec::new(),
            relevant: Vec::new(),
            left_out: Vec::new(),
            text: String::new(),
            tokens: 0,
        };
        let settings = self.settings.get();
        if !settings.enabled {
            return Ok(skipped(MemoryPreviewSkip::MemoryOff, None));
        }
        // A `/` prompt carries no memory slot at all (the bundle defers to the
        // next plain prompt), so the preview shows nothing rather than a
        // bundle that could never be sent.
        if slash_command {
            return Ok(MemoryPreview {
                skipped: None,
                ..skipped(MemoryPreviewSkip::MemoryOff, None)
            });
        }
        let path = match (
            workspace_path.filter(|path| !path.trim().is_empty()),
            project_id,
        ) {
            (Some(path), _) => Some(path),
            (None, Some(id)) => match &self.projects {
                Some(projects) => projects
                    .list()
                    .await
                    .into_iter()
                    .find(|project| project.id == id)
                    .map(|project| project.path),
                None => None,
            },
            (None, None) => None,
        };
        let Some(path) = path else {
            return Ok(skipped(MemoryPreviewSkip::NoProject, None));
        };
        let Some(project) = self.workspace_project(&path).await else {
            return Ok(skipped(MemoryPreviewSkip::NoProject, None));
        };
        let name = Some(project.display_name.clone());
        if super::super::scope::checkout_excluded(
            &self.store,
            &project.key,
            Some(&project.anchor_key),
        )
        .await
        .map_err(proto)?
        {
            return Ok(skipped(MemoryPreviewSkip::ProjectExcluded, name));
        }
        if !settings.automatic_retrieval {
            return Ok(skipped(MemoryPreviewSkip::AutomaticOff, name));
        }
        let scope = self
            .resolver
            .scope_set(&project.key, true)
            .await
            .map_err(proto)?;
        let access = Access::Scoped(scope);
        let already: HashSet<(MemoryId, u32)> = HashSet::new();
        // As `prepare` does for a session's first prompt.
        let core_budget = rein_memory::budget::clamp_to_window(settings.core_budget_tokens, None);
        let relevant_budget = rein_memory::budget::clamp_to_window(
            settings
                .relevant_budget_tokens
                .min(rein_memory::budget::RELEVANT_MAX_TOKENS),
            None,
        );
        let core = self.clean_for_model(
            self.store
                .core_candidates(&access, 50)
                .await
                .map_err(proto)?,
        );
        let hits = if prompt.trim().is_empty() {
            Vec::new()
        } else {
            let (root, cwd_rel) = workspace_scope(&project, &path);
            let query = QueryContext {
                cwd_rel: cwd_rel.as_deref(),
                workspace_root: Some(root.as_path()),
                already: Some(&already),
                ..QueryContext::inject(&prompt)
            };
            self.clean_hits_for_model(
                retrieve(&self.store, &access, &query, &MemoryFilter::default(), 20)
                    .await
                    .map_err(proto)?,
            )
        };
        let scores: HashMap<MemoryId, f64> = hits
            .iter()
            .map(|hit| (hit.memory.id.clone(), hit.score))
            .collect();
        let gated: Vec<Memory> = hits.iter().map(|hit| hit.memory.clone()).collect();
        let assembly = assemble(core, hits, &already, core_budget, relevant_budget);
        let mut notes: HashMap<MemoryId, Memory> = assembly
            .chosen
            .iter()
            .map(|item| (item.memory.id.clone(), item.memory.clone()))
            .collect();
        let core_ids: HashSet<MemoryId> = assembly
            .chosen
            .iter()
            .filter(|item| item.tier == MemoryTier::Core)
            .map(|item| item.memory.id.clone())
            .collect();
        let request = MemoryContextRequest {
            thread_id: ThreadId::new(PREVIEW_THREAD),
            parent_thread_id: None,
            workspace_path: path,
            harness: HarnessKind::ClaudeCode,
            generation: 0,
            session_key: PREVIEW_THREAD.to_owned(),
            prompt,
            context_window: None,
            since: None,
        };
        let live = self.store.live_secrets();
        let (slots, entries) = finish(
            &self.store,
            FinishInput {
                request: &request,
                access: &access,
                assembly,
                already: &already,
                bundle: true,
                live: live.as_ref(),
            },
        )
        .await
        .map_err(proto)?
        .unwrap_or_default();
        let mut preview = MemoryPreview {
            skipped: None,
            project: name,
            slash_command,
            core: Vec::new(),
            index: Vec::new(),
            relevant: Vec::new(),
            left_out: Vec::new(),
            text: [slots.update, slots.core, slots.index, slots.relevant]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n\n"),
            tokens: 0,
        };
        preview.tokens = rein_memory::budget::estimate_tokens(&preview.text);
        let mut sent: HashSet<MemoryId> = HashSet::new();
        for entry in entries {
            let memory = match notes.remove(&entry.memory_id) {
                Some(memory) => Some(memory),
                None => self
                    .store
                    .get(&entry.memory_id, &access)
                    .await
                    .map_err(proto)?,
            };
            let Some(memory) = memory else { continue };
            sent.insert(memory.id.clone());
            let item = MemoryPreviewItem {
                handle: memory.handle.clone(),
                title: memory.title.clone(),
                scope: memory.scope.kind,
                tier: entry.tier,
                tokens: entry.tokens,
                reasons: entry.reasons,
                score: scores.get(&memory.id).copied(),
                id: memory.id,
            };
            match entry.tier {
                MemoryTier::Core => preview.core.push(item),
                MemoryTier::Index => preview.index.push(item),
                MemoryTier::Relevant => preview.relevant.push(item),
                MemoryTier::Update => {}
            }
        }
        for memory in gated {
            if sent.contains(&memory.id) && !core_ids.contains(&memory.id) {
                continue;
            }
            if core_ids.contains(&memory.id) {
                // Already sent in core: the relevant tier never repeats it.
                preview.left_out.push(left_out(&memory, &scores, "in core"));
            } else if !sent.contains(&memory.id) {
                preview.left_out.push(left_out(&memory, &scores, "budget"));
            }
        }
        Ok(preview)
    }
}

fn left_out(memory: &Memory, scores: &HashMap<MemoryId, f64>, why: &str) -> MemoryPreviewItem {
    MemoryPreviewItem {
        id: memory.id.clone(),
        handle: memory.handle.clone(),
        title: memory.title.clone(),
        scope: memory.scope.kind,
        tier: MemoryTier::Relevant,
        tokens: 0,
        reasons: vec![why.to_owned()],
        score: scores.get(&memory.id).copied(),
    }
}

fn zip_files(files: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>, String> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in files {
        writer
            .start_file(name, options)
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&bytes)
            .map_err(|error| error.to_string())?;
    }
    writer
        .finish()
        .map(Cursor::into_inner)
        .map_err(|error| error.to_string())
}

/// The notes of one picked file: a rein export zip (its `memory.json` when
/// present, else its Markdown files), a `memory.json`, or one Markdown file.
/// Answers the notes and how many could not be used.
fn read_file(name: &str, bytes: &[u8]) -> Result<(Vec<ImportItem>, u32), String> {
    let lower = name.to_lowercase();
    if lower.ends_with(".zip") || bytes.starts_with(b"PK\x03\x04") {
        return read_zip(bytes);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "that file is not text; pick a rein export (.zip, .json or .md)".to_owned())?;
    if lower.ends_with(".json") || text.trim_start().starts_with('{') {
        return read_json(text);
    }
    read_markdown(text)
}

fn read_json(text: &str) -> Result<(Vec<ImportItem>, u32), String> {
    let export: rein_protocol::MemoryExport = serde_json::from_str(text)
        .map_err(|_| "that file is not a rein memory export".to_owned())?;
    Ok(rein_memory::import::from_export(&export))
}

fn read_markdown(text: &str) -> Result<(Vec<ImportItem>, u32), String> {
    match rein_memory::import::from_markdown(text) {
        Ok(items) if items.is_empty() => Err(
            "that Markdown file does not say whose memory it is; import a file rein exported"
                .to_owned(),
        ),
        Ok(items) => Ok((items, 0)),
        Err(errors) => Err(format!(
            "that Markdown file has a problem on line {}: {}",
            errors[0].line, errors[0].message
        )),
    }
}

fn read_zip(bytes: &[u8]) -> Result<(Vec<ImportItem>, u32), String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| "that file is not a zip rein can read".to_owned())?;
    if archive.len() > IMPORT_MAX_FILES {
        return Err("that zip holds too many files to be a rein export".to_owned());
    }
    let mut json: Option<String> = None;
    let mut markdown: BTreeMap<String, String> = BTreeMap::new();
    let mut unreadable = 0;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| "that zip is damaged".to_owned())?;
        if !entry.is_file() {
            continue;
        }
        let name = entry.name().to_owned();
        let wanted = name == "memory.json"
            || name == "global.md"
            || (name.starts_with("projects/") && name.ends_with(".md"));
        if !wanted {
            continue;
        }
        let mut text = String::new();
        let read = (&mut entry)
            .take(IMPORT_MAX_FILE_BYTES + 1)
            .read_to_string(&mut text);
        if read.is_err() || text.len() as u64 > IMPORT_MAX_FILE_BYTES {
            unreadable += 1;
            continue;
        }
        if name == "memory.json" {
            json = Some(text);
        } else {
            markdown.insert(name, text);
        }
    }
    // The JSON holds everything the Markdown files do, and more.
    if let Some(json) = json {
        let (items, skipped) = read_json(&json)?;
        return Ok((items, skipped + unreadable));
    }
    if markdown.is_empty() {
        return Err("that zip holds no rein memory".to_owned());
    }
    let mut items = Vec::new();
    for text in markdown.values() {
        match rein_memory::import::from_markdown(text) {
            Ok(found) if !found.is_empty() => items.extend(found),
            _ => unreadable += 1,
        }
    }
    Ok((items, unreadable))
}

/// Claude Code's folder on this computer (`CLAUDE_CONFIG_DIR`, else
/// `~/.claude`).
fn claude_home() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    match rein_harness::harness_home(HarnessKind::ClaudeCode, &home) {
        Ok(Some(path)) => Some(path),
        _ => Some(home.join(".claude")),
    }
}

/// The auto-memory notes found under `<claude home>/projects`.
#[derive(Default)]
struct ClaudeFiles {
    /// Each note with the folder name it was kept under.
    notes: Vec<(String, rein_memory::import::ClaudeNote)>,
    /// Files that could not be read or were too long.
    unreadable: u32,
}

fn read_claude_files(root: &Path) -> ClaudeFiles {
    let mut found = ClaudeFiles::default();
    let Ok(folders) = std::fs::read_dir(root) else {
        return found;
    };
    let mut read = 0usize;
    let mut folders: Vec<_> = folders.flatten().collect();
    folders.sort_by_key(std::fs::DirEntry::file_name);
    for folder in folders {
        let Some(name) = folder.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let memory = folder.path().join("memory");
        let Ok(meta) = std::fs::symlink_metadata(&memory) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&memory) else {
            continue;
        };
        let mut files: Vec<_> = files.flatten().collect();
        files.sort_by_key(std::fs::DirEntry::file_name);
        for file in files {
            let path = file.path();
            let is_note =
                path.extension().is_some_and(|ext| ext == "md") && file.file_name() != "MEMORY.md";
            if !is_note {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            read += 1;
            if read > IMPORT_MAX_FILES {
                return found;
            }
            if meta.len() > CLAUDE_MAX_FILE_BYTES {
                found.unreadable += 1;
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                found.unreadable += 1;
                continue;
            };
            if let Some(note) = rein_memory::import::parse_claude(&text) {
                found.notes.push((name.clone(), note));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    #[test]
    fn project_names_become_safe_file_names() {
        assert_eq!(file_stem("rein"), "rein");
        assert_eq!(file_stem("my app/../x"), "my-app-..-x");
        assert_eq!(file_stem("///"), "project");
    }

    #[test]
    fn a_zip_prefers_its_json_and_otherwise_reads_its_markdown() {
        let markdown = "# rein — memory about you\n<!-- rein memory · about you · Each \"##\" block is one note. Delete a block to archive it. -->\n\n## Use pnpm\n<!-- kind=preference -->\nNever npm.\n";
        let only_markdown =
            zip_files(vec![("global.md".into(), markdown.as_bytes().to_vec())]).unwrap();
        let (items, unreadable) = read_file("rein-memory.zip", &only_markdown).unwrap();
        assert_eq!(unreadable, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Use pnpm");
        assert_eq!(items[0].scope_kind, MemoryScopeKind::Global);

        let export = rein_protocol::MemoryExport {
            version: 1,
            exported_at: Utc::now(),
            memories: Vec::new(),
            revisions: Vec::new(),
        };
        let both = zip_files(vec![
            ("memory.json".into(), serde_json::to_vec(&export).unwrap()),
            ("global.md".into(), markdown.as_bytes().to_vec()),
        ])
        .unwrap();
        let (items, _) = read_file("export.zip", &both).unwrap();
        assert!(items.is_empty(), "the JSON wins over the Markdown");
        assert!(read_file("x.zip", b"PK\x03\x04 broken").is_err());
        assert!(read_file("notes.md", b"## A\n<!-- kind=fact -->\n").is_err());
    }

    #[test]
    fn claude_files_are_read_per_folder_and_the_index_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let memory = dir.path().join("-home-me-repo").join("memory");
        std::fs::create_dir_all(&memory).unwrap();
        std::fs::write(memory.join("MEMORY.md"), "- [a](a.md)\n").unwrap();
        std::fs::write(
            memory.join("a.md"),
            "---\nname: a\ndescription: Prefers pnpm\ntype: user\n---\nNever npm.\n",
        )
        .unwrap();
        std::fs::write(memory.join("b.md"), "x".repeat(70 * 1024)).unwrap();
        let found = read_claude_files(dir.path());
        assert_eq!(found.notes.len(), 1);
        assert_eq!(found.notes[0].0, "-home-me-repo");
        assert_eq!(found.unreadable, 1);
    }
}
