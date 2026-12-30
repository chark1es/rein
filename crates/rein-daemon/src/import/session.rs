//! Importing one saved conversation for an agent.
//!
//! The person's import works on whole projects. An agent asked to continue one
//! conversation must not bring in the others, so this finds a single
//! transcript and turns only that one into a thread. Which transcripts may be
//! read, how they are grouped, how an imported one is recognised and what is
//! kept of it are the project import's own checks.
//!
//! A conversation a rein thread already runs is left out: rein's own sessions
//! are saved in the same folders, and importing one would make a second thread
//! write to it.

use std::ops::ControlFlow;

use rein_protocol::HarnessKind;

use super::*;
use crate::threads::AGENT_LAUNCH_PREFIX;

/// The source keys of the saved conversations `sessions` names.
pub(super) fn owned_keys(sessions: Vec<(HarnessKind, String)>) -> HashSet<String> {
    sessions
        .into_iter()
        .filter_map(|(harness, id)| {
            let source = match harness {
                HarnessKind::ClaudeCode => ImportSource::ClaudeCode,
                HarnessKind::Codex => ImportSource::Codex,
                _ => return None,
            };
            Some(session_key(source, &id))
        })
        .collect()
}

#[cfg(test)]
mod tests;

/// Transcript heads one lookup reads. A project import stops at its own quota;
/// a lookup has none, so an old conversation can still be named.
const MAX_HEADS: usize = 2_000;
const DEFERRED_WARNING: &str = "A newer saved conversation could not be checked.";

/// The project a saved conversation belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionProject {
    pub(crate) key: String,
    pub(crate) name: String,
    path: String,
}

/// One saved conversation to choose from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedSession {
    pub(crate) source: ImportSource,
    /// The harness's own id. A transcript that records none cannot be named.
    pub(crate) session_id: Option<String>,
    /// Its saved name or the first line of its first request.
    pub(crate) title: Option<String>,
    /// When its transcript was last written.
    pub(crate) last_active: DateTime<Utc>,
    /// The thread it was imported as.
    pub(crate) thread_id: Option<ThreadId>,
}

/// Part of a project's saved conversations, newest first.
#[derive(Clone, Debug)]
pub(crate) struct SessionPage {
    pub(crate) project: SessionProject,
    pub(crate) sessions: Vec<SavedSession>,
    /// Older ones follow.
    pub(crate) more: bool,
    pub(crate) warnings: Vec<String>,
}

/// One conversation found on disk, ready to import.
#[derive(Clone, Debug)]
pub(crate) struct FoundSession {
    pub(crate) session: SavedSession,
    pub(crate) project: SessionProject,
    file: ConversationFile,
    /// The identity the transcript's head gives it.
    head_key: String,
    /// A file-name fallback is provisional unless explicitly selected.
    check_id: bool,
}

/// The thread one conversation became.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportedSession {
    pub(crate) thread_id: ThreadId,
    /// `false` when it had been imported before.
    pub(crate) created: bool,
    pub(crate) warnings: Vec<String>,
}

/// What a walk over the transcripts met besides the conversations it visited.
#[derive(Default)]
struct Walk {
    project: Option<SessionProject>,
    deferred: bool,
    /// Transcripts that cannot be imported, and why.
    unusable: Vec<(PathBuf, String)>,
    /// The picker window ended before all transcripts were seen.
    capped: bool,
}

/// Everything a lookup reads, so it can run off the async runtime.
struct Lookup {
    cache: cache::HeadCache,
    cancel: Cancel,
    home: PathBuf,
    claude_home: PathBuf,
    codex_home: PathBuf,
    imported: ImportedSources,
    /// The conversations rein's threads run, by source key.
    owned: HashSet<String>,
    /// Both paths see this many newest files. One more head is reserved
    /// for looking up an older transcript by filename.
    window: usize,
    #[cfg(test)]
    search_spent: u64,
}

impl Lookup {
    /// Visits the project's conversations, newest first, until `visit` breaks.
    /// A filename can locate a session beyond the preview limit, but it
    /// cannot outrank a newer copy. The second argument says whether a
    /// rein thread already runs the conversation without having imported it.
    fn walk(
        &self,
        project_key: &str,
        named: Option<&str>,
        stop_on_deferred: bool,
        warnings: &mut Vec<String>,
        mut visit: impl FnMut(FoundSession, bool) -> ControlFlow<()>,
    ) -> Walk {
        let candidates = discover_all(&self.claude_home, &self.codex_home, warnings, &self.cancel);
        let mut walk = Walk {
            capped: candidates.len() > self.window,
            ..Walk::default()
        };
        let mut heads = Heads {
            cache: self.cache.clone(),
            cancel: self.cancel.clone(),
            lookup: true,
            #[cfg(test)]
            search_spent: self.search_spent,
            ..Heads::default()
        };
        let names = Arc::new(names::CodexNames::new(&self.codex_home));
        let mut older = named;
        for (index, candidate) in candidates.into_iter().enumerate() {
            if self.cancel.is_cancelled() {
                break;
            }
            if index >= self.window {
                let Some(id) = older else { break };
                if !file_names_session(&candidate.path, id) {
                    continue;
                }
                older = None;
            }
            let located = match examine(&candidate, &self.home, &self.imported, &mut heads, true) {
                Examined::Located(located) => *located,
                Examined::Deferred(id) => {
                    if let (Some(want), Some(saw)) = (named, id.as_deref())
                        && want != saw
                    {
                        continue;
                    }
                    walk.deferred = true;
                    if stop_on_deferred {
                        break;
                    }
                    continue;
                }
                Examined::Hidden => continue,
                Examined::Commands => {
                    if named.is_some_and(|id| file_names_session(&candidate.path, id)) {
                        walk.unusable
                            .push((candidate.path, SkipReason::OnlyCommands.message().into()));
                    }
                    continue;
                }
                Examined::Unusable(warning) => {
                    walk.unusable.push((candidate.path, warning));
                    continue;
                }
            };
            if located.key != project_key {
                continue;
            }
            if !located.peek.missing.is_empty() {
                warnings.push(FOLDER_WARNING.to_owned());
            }
            let project = SessionProject {
                key: located.key.clone(),
                name: located.name.clone(),
                path: located.path.display().to_string(),
            };
            walk.project.get_or_insert_with(|| project.clone());
            let owned = located.claim.is_none() && self.owned.contains(&located.head_key);
            let codex_names = (candidate.source == ImportSource::Codex).then(|| Arc::clone(&names));
            let session_id = located
                .claim
                .as_deref()
                .and_then(|claim| claimed_session(candidate.source, claim))
                .or(located.peek.session_id);
            let title = codex_names
                .as_ref()
                .and_then(|names| names.get(session_id.as_deref()))
                .map(str::to_owned)
                .or_else(|| {
                    located
                        .peek
                        .first_prompt
                        .map(|title| rein_forge::redact(&title))
                });
            let found = FoundSession {
                session: SavedSession {
                    source: candidate.source,
                    session_id,
                    title,
                    last_active: candidate.mtime,
                    thread_id: located
                        .claim
                        .as_ref()
                        .and_then(|claim| self.imported.threads.get(claim))
                        .cloned(),
                },
                project,
                file: ConversationFile {
                    identity: Some(blake3::hash(located.head_key.as_bytes())),
                    candidate,
                    already_imported: located.claim.is_some(),
                    codex_names,
                    project: ProjectLocation { root: located.path },
                },
                head_key: located.head_key,
                check_id: named.is_some() || located.peek.named_session,
            };
            if visit(found, owned).is_break() {
                // What lies beyond was not needed.
                walk.capped = false;
                break;
            }
        }
        walk
    }

    fn page(&self, project_key: &str, offset: usize, limit: usize) -> Option<SessionPage> {
        let mut warnings = Vec::new();
        // Copies of one conversation are one choice: the newest.
        let mut seen = HashSet::new();
        let mut met = 0usize;
        let mut sessions = Vec::new();
        let mut more = false;
        let walk = self.walk(project_key, None, false, &mut warnings, |found, owned| {
            if owned || !seen.insert(found.identity()) {
                return ControlFlow::Continue(());
            }
            met += 1;
            if met <= offset {
                return ControlFlow::Continue(());
            }
            if sessions.len() == limit {
                more = true;
                return ControlFlow::Break(());
            }
            sessions.push(found.session);
            ControlFlow::Continue(())
        });
        if walk.capped {
            warnings.push(format!(
                "Only the {} newest transcripts on this computer were read; name an older conversation by its session id.",
                self.window
            ));
        }
        warnings.extend(walk.unusable.into_iter().map(|(_, warning)| warning));
        warnings.sort();
        warnings.dedup();
        if walk.deferred {
            // The agent sees only the first few warnings.
            warnings.insert(0, DEFERRED_WARNING.to_owned());
        }
        Some(SessionPage {
            project: walk.project?,
            sessions,
            more,
            warnings,
        })
    }

    /// The conversation called `session_id`, else the newest that is not the
    /// thread `except`.
    fn find(
        &self,
        key: &str,
        session_id: Option<&str>,
        except: &ThreadId,
    ) -> Result<FoundSession, ProtoError> {
        let mut result = None;
        let walk = self.walk(key, session_id, true, &mut Vec::new(), |found, owned| {
            match session_id {
                Some(id) if found.session.session_id.as_deref() != Some(id) => {
                    return ControlFlow::Continue(());
                }
                Some(_) if owned => {
                    result = Some(Err(runs_in_rein()));
                    return ControlFlow::Break(());
                }
                None if owned || found.session.thread_id.as_ref() == Some(except) => {
                    return ControlFlow::Continue(());
                }
                _ => {}
            }
            result = Some(Ok(found));
            ControlFlow::Break(())
        });
        if walk.deferred {
            return Err(ProtoError::new(
                ProtoErrorCode::Conflict,
                DEFERRED_WARNING,
                "Scan again or specify the exact session id.",
            ));
        }
        if let Some(result) = result {
            return result;
        }
        // The named conversation can be there and still not be importable.
        if let Some(reason) = session_id.and_then(|id| {
            walk.unusable
                .iter()
                .find(|(path, _)| file_names_session(path, id))
                .map(|(_, reason)| reason.clone())
        }) {
            return Err(ProtoError::plain(ProtoErrorCode::InvalidRequest, reason));
        }
        let message = match (&walk.project, session_id) {
            (None, _) => format!("No saved conversations of `{key}` were found."),
            (Some(project), Some(_)) => {
                format!(
                    "{} has no saved conversation with that session id.",
                    project.name
                )
            }
            (Some(project), None) => {
                format!("{} has no saved conversation to import.", project.name)
            }
        };
        let hint = if walk.capped {
            format!(
                "Only the {} newest transcripts on this computer were read.",
                self.window
            )
        } else {
            "Scan again; the transcript may have been removed.".to_owned()
        };
        Err(ProtoError::new(ProtoErrorCode::NotFound, message, hint))
    }
}

impl FoundSession {
    /// What copies of one conversation share.
    fn identity(&self) -> String {
        match &self.session.session_id {
            Some(id) => session_key(self.file.candidate.source, id),
            None => self.head_key.clone(),
        }
    }
}

/// The source key of a conversation that has a session id.
fn session_key(source: ImportSource, id: &str) -> String {
    // The path is only read without an id.
    rein_protocol::source_key(source, Some(id), "")
}

/// The session id a stored claim names.
fn claimed_session(source: ImportSource, claim: &str) -> Option<String> {
    claim
        .strip_prefix(source.as_str())?
        .strip_prefix(":session:")
        .map(str::to_owned)
}

/// Whether a transcript's file name carries `id`: Claude Code names the file
/// after the session. A Codex rewind adds a rollout id after the session
/// id, so both the original and its rewinds must keep their mtime order.
fn file_names_session(path: &Path, id: &str) -> bool {
    let Some(stem) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(codex::rollout_stem)
    else {
        return false;
    };
    let names_id = |name: &str| {
        name.strip_suffix(id)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with(['-', '_']))
    };
    names_id(stem)
        || stem
            .rsplit_once('_')
            .is_some_and(|(base, rollout)| !rollout.is_empty() && names_id(base))
}

fn runs_in_rein() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Conflict,
        "That conversation is a rein thread's own, so there is nothing to import.",
        "Continue the thread instead.",
    )
}

fn changed_session() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Conflict,
        "The saved conversation no longer matches the selected session or project.",
        "Scan again before importing it.",
    )
}

fn internal(error: impl std::fmt::Display) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::Internal, error.to_string())
}

fn nothing_to_import(reason: &str) -> ProtoError {
    ProtoError::plain(
        ProtoErrorCode::InvalidRequest,
        format!("That conversation was not imported: {reason}."),
    )
}

impl ImportService {
    /// Lists a project's saved conversations, newest first, without changing
    /// anything. `None` when it has none.
    pub(crate) async fn sessions(
        &self,
        project_key: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Option<SessionPage>, ProtoError> {
        let lookup = self.lookup().await?;
        let _stop = StopOnDrop(lookup.cancel.clone());
        let key = project_key.to_owned();
        let mut page = tokio::task::spawn_blocking(move || lookup.page(&key, offset, limit))
            .await
            .map_err(internal)?;
        if let Some(page) = &mut page {
            page.warnings.splice(0..0, self.home_warnings.clone());
        }
        Ok(page)
    }

    /// Finds the conversation to import without changing anything: the one
    /// called `session_id`, else the project's newest. An imported one counts,
    /// so asking for the newest twice never moves on to an older one. The
    /// newest is never the thread `except`, whose own transcript is being
    /// written while it asks.
    pub(crate) async fn find_session(
        &self,
        project_key: &str,
        session_id: Option<&str>,
        except: &ThreadId,
    ) -> Result<FoundSession, ProtoError> {
        let lookup = self.lookup().await?;
        let _stop = StopOnDrop(lookup.cancel.clone());
        let key = project_key.to_owned();
        let session = session_id.map(str::to_owned);
        let except = except.clone();
        tokio::task::spawn_blocking(move || lookup.find(&key, session.as_deref(), &except))
            .await
            .map_err(internal)?
    }

    /// Imports one conversation for an agent, or finds the thread it already
    /// is. No other conversation is touched.
    ///
    /// The new thread is marked as made by an agent, so it cannot coordinate
    /// other threads. One the person imported keeps being theirs.
    pub(crate) async fn import_session(
        &self,
        found: FoundSession,
    ) -> Result<ImportedSession, ProtoError> {
        let _one_at_a_time = self.single.lock().await;
        let mut remaining = MAX_PROJECT_BYTES;
        let (request, warning) = prepare(
            &found.file,
            &self.host,
            &self.home,
            &mut remaining,
            &self.cache,
        )
        .await
        .map_err(|failure| match failure {
            ImportFailure::Skipped(SkipReason::DifferentProject | SkipReason::DifferentSession) => {
                changed_session()
            }
            ImportFailure::Skipped(reason) => nothing_to_import(reason.message()),
            ImportFailure::Failed => nothing_to_import("its transcript could not be read"),
        })?
        .ok_or_else(|| nothing_to_import("there is nothing in it to import"))?;
        if found.check_id && request.resume_id != found.session.session_id {
            return Err(changed_session());
        }
        let key = request.source_key.clone();
        let imported = self.claims().await?;
        if let Some(thread_id) = imported.threads.get(&key) {
            return self
                .reuse_import(thread_id.clone(), &found.file.project, warning)
                .await;
        }
        if let Some(id) = request.resume_id.as_deref()
            && self
                .journal
                .owns_session(request.source, id)
                .await
                .map_err(internal)?
        {
            return Err(runs_in_rein());
        }
        let start_id = format!(
            "{AGENT_LAUNCH_PREFIX}import:{}",
            uuid::Uuid::now_v7().simple()
        );
        let created = self
            .threads
            .import_thread_with_start(request, Some(start_id))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "could not create an imported thread");
                internal("That conversation could not be turned into a thread.")
            })?;
        // A concurrent import leaves a claim. If a regular thread took the
        // session instead, the transaction rejected our claim entirely.
        let thread_id = self.claims().await?.threads.remove(&key).ok_or_else(|| {
            if created {
                internal("The imported thread could not be found.")
            } else {
                runs_in_rein()
            }
        })?;
        if !created {
            return self
                .reuse_import(thread_id, &found.file.project, warning)
                .await;
        }
        let mut warnings = Vec::new();
        let project = &found.project;
        if !self
            .projects
            .list()
            .await
            .iter()
            .any(|registered| registered.path == project.path)
        {
            warnings.extend(add_project(&self.projects, project.path.clone(), &project.name).await);
        }
        if warnings.is_empty() {
            registration::finished(self.journal.as_ref(), &project.path).await;
        }
        warnings.extend(warning.map(str::to_owned));
        Ok(ImportedSession {
            thread_id,
            created,
            warnings,
        })
    }

    /// A rewind can carry the original id into a different checkout. The
    /// caller may send a prompt to the returned thread, so verify its actual
    /// workspace as well as the project recorded for the sidebar.
    async fn reuse_import(
        &self,
        thread_id: ThreadId,
        project: &ProjectLocation,
        warning: Option<&str>,
    ) -> Result<ImportedSession, ProtoError> {
        let meta = self
            .threads
            .thread_meta(&thread_id)
            .await
            .ok_or_else(changed_session)?;
        let grouping = meta.project_path();
        let project = project.clone();
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || {
            project
                .verify(Path::new(&meta.workspace_path), &home)
                .map_err(|_| changed_session())?;
            if let Some(path) = grouping
                && normalise_path(Path::new(&path)) != normalise_path(&project.root)
            {
                return Err(changed_session());
            }
            Ok(())
        })
        .await
        .map_err(internal)??;
        Ok(ImportedSession {
            thread_id,
            created: false,
            warnings: warning.into_iter().map(str::to_owned).collect(),
        })
    }

    async fn claims(&self) -> Result<ImportedSources, ProtoError> {
        self.journal
            .list_imported_sources()
            .await
            .map(ImportedSources::from_records)
            .map_err(internal)
    }

    /// The source keys of the conversations rein's threads run.
    async fn owned(&self) -> Result<HashSet<String>, ProtoError> {
        let sessions = self.journal.owned_sessions().await.map_err(internal)?;
        Ok(owned_keys(sessions))
    }

    async fn lookup(&self) -> Result<Lookup, ProtoError> {
        Ok(Lookup {
            cache: self.cache.clone(),
            cancel: Cancel::new(),
            home: self.home.clone(),
            claude_home: self.claude_home.clone(),
            codex_home: self.codex_home.clone(),
            imported: self.claims().await?,
            owned: self.owned().await?,
            window: MAX_HEADS - 1,
            #[cfg(test)]
            search_spent: 0,
        })
    }
}
