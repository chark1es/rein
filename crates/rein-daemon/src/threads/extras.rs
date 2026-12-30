//! Thread extras (ADR-112): regenerate a title, move a thread to another
//! project, turn a chat into a project, side chats, and the linked pull
//! request a row shows.
//!
//! Each is a small operation on one record; the rules that decide them live
//! here so `threads.rs` keeps only the hooks.

use super::*;

/// Longest side-chat question, in characters.
pub const MAX_SIDE_QUESTION_CHARS: usize = 20_000;
/// How many times a move reads a thread's family again when a side chat or
/// subagent appeared while it closed the gates.
const MOVE_FAMILY_ATTEMPTS: usize = 3;

/// A family's thread ids in order, to compare two reads of it.
fn family_ids(family: &[(ThreadId, ThreadHandle)]) -> Vec<&str> {
    let mut ids: Vec<&str> = family.iter().map(|(id, _)| id.as_str()).collect();
    ids.sort_unstable();
    ids
}
/// Longest side-chat title, in characters, before an ellipsis.
const SIDE_TITLE_CHARS: usize = 80;

/// The title a side chat gets from its question: the first non-empty line,
/// cut at [`SIDE_TITLE_CHARS`].
pub(crate) fn side_chat_title(question: &str) -> String {
    let line = question
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= SIDE_TITLE_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(SIDE_TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Why a thread cannot move to another project right now, if it cannot.
///
/// The same in-flight work that refuses a provider switch refuses a move: the
/// next turn starts a fresh session in the new folder, so nothing may still
/// belong to the old one.
pub(crate) fn move_refusal(
    running: bool,
    queued: usize,
    parked: bool,
    resume_armed: bool,
    approvals: usize,
    starting: bool,
) -> Option<&'static str> {
    // The order is the provider switch's: the reason the person meets first.
    if running {
        Some("A turn is running. Move the thread once it ends.")
    } else if queued > 0 {
        Some("Messages are waiting in the queue. Send or remove them, then move the thread.")
    } else if parked {
        Some("A prompt is parked. Send or discard it, then move the thread.")
    } else if resume_armed {
        Some("The thread will resume after a usage limit. Cancel the resume, then move the thread.")
    } else if approvals > 0 {
        Some("The agent is waiting for an answer. Answer it, then move the thread.")
    } else if starting {
        Some("The agent's session is starting. Wait a moment, then move the thread.")
    } else {
        None
    }
}

impl ThreadRecord {
    fn move_refusal(&self) -> Option<&'static str> {
        if self.move_closed() {
            return Some("This thread is moving or has moved.");
        }
        move_refusal(
            self.active.is_some(),
            self.meta.queued.len(),
            self.meta.parked.is_some(),
            self.scheduled_limit.is_some() || self.resume_at.is_some(),
            self.pending_approvals.len(),
            matches!(self.session, SessionSlot::Starting(_)),
        )
    }
}

impl ThreadManager {
    /// Writes a new title with the title model (**Regenerate title**).
    ///
    /// The summary says `title_generating` while the model works, so every
    /// client can show it. The model sees what a first title sees: the
    /// thread's first prompt and its folder name. A rename that lands while
    /// it works wins, and the generated title is dropped. The work runs in
    /// its own task, so a client that disconnects cannot leave the flag set.
    pub async fn regenerate_thread_title(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadSummary, ManagerError> {
        let Some(service) = self.inner.text_generation.get().cloned() else {
            return Err(ManagerError::Refused {
                message: "No title model is set up on this computer.".into(),
                hint: Some("Pick a title model in Settings → Threads.".into()),
            });
        };
        if !service.titles_enabled().await {
            return Err(ManagerError::Refused {
                message: "The title model is Off.".into(),
                hint: Some("Pick a title model in Settings → Threads, then try again.".into()),
            });
        }
        let handle = self.inner.handle(thread_id).await?;
        let prompt = self
            .inner
            .journaled_history(thread_id)
            .await?
            .into_iter()
            .find(|entry| {
                entry.message.role == MessageRole::User && !entry.message.text.trim().is_empty()
            })
            .map(|entry| agent_delivery::without_attribution(&entry.message.text).to_owned());
        let Some(prompt) = prompt else {
            return Err(ManagerError::Refused {
                message: "This thread has no message to write a title from yet.".into(),
                hint: Some("Send a message first, or rename the thread yourself.".into()),
            });
        };
        let (epoch, workspace, harness) = {
            let mut record = handle.lock().await;
            record.check_move_open()?;
            if record.closed {
                return Err(ManagerError::NotFound(format!(
                    "thread {thread_id} is closed"
                )));
            }
            if record.title_generating {
                return Err(ManagerError::Conflict(
                    "A new title is already being written for this thread.".into(),
                ));
            }
            crate::server::check_effect().map_err(|e| ManagerError::Conflict(e.message))?;
            record.title_generating = true;
            if let Err(error) = self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
                record.title_generating = false;
                return Err(error);
            }
            (
                record.rename_epoch,
                record.meta.workspace_path.clone(),
                record.meta.harness,
            )
        };
        let inner = Arc::clone(&self.inner);
        let id = thread_id.clone();
        tokio::spawn(async move {
            // The model call runs in a task of its own, so a backend that
            // panics ends as a failure here and the flag is still cleared.
            let generated =
                tokio::spawn(
                    async move { service.thread_title(&prompt, &workspace, harness).await },
                )
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "the title model stopped");
                    Err(TextGenerationError::Local(
                        "the title model stopped unexpectedly".into(),
                    ))
                });
            inner.finish_title_regeneration(&id, epoch, generated).await
        })
        .await
        .map_err(|error| ManagerError::Internal(format!("the title job stopped: {error}")))?
    }

    /// Moves a thread to another project's folder on the same host.
    ///
    /// The conversation moves; files stay where they are. The thread stops
    /// owning its old worktree or chat folder (both are left on disk, and a
    /// worktree is only ever removed when named), the provider session ends,
    /// and the next turn starts a fresh one in `project_path` with a bounded
    /// handoff of the conversation, exactly as after a provider switch. A
    /// `ThreadMoved` divider tells every client what happened.
    ///
    /// The thread's side chats and subagents (and theirs) move with it, in
    /// the same operation: all of them are checked before anything changes,
    /// so a move is refused while any of them is busy and none moves alone.
    pub async fn move_thread_to_project(
        &self,
        thread_id: &ThreadId,
        project_path: &str,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        // The settings and switch gates of the thread and of every child keep
        // a Send, a setting change or a provider switch from interleaving with
        // the move. They are taken in id order, like an approval's two gates,
        // so two operations on overlapping threads never wait on each other.
        //
        // A side chat takes its parent's switch gate while it is made, so once
        // the parent's gate is held no new one can appear; one made between
        // reading the family and closing the gates is found by the second
        // read, and the gates are taken again with it included.
        let mut attempts = 0;
        let (family, _settings, _switches) = loop {
            let family = self.inner.thread_family(thread_id).await;
            if self.owns_damaged_descendant(thread_id)
                || family
                    .iter()
                    .any(|(id, _)| self.owns_damaged_descendant(id))
            {
                return Err(ManagerError::Conflict("A child thread could not be read. Repair its saved data before moving this family.".into()));
            }
            #[cfg(test)]
            self.inner.pause_move_family().await;
            let mut gated: Vec<(ThreadId, ThreadHandle)> = family.clone();
            gated.push((thread_id.clone(), handle.clone()));
            gated.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
            let mut settings = Vec::with_capacity(gated.len());
            for (_, gated_handle) in &gated {
                let gate = gated_handle.lock().await.settings_lock.clone();
                settings.push(gate.lock_owned().await);
            }
            let mut switches = Vec::with_capacity(gated.len());
            for (_, gated_handle) in &gated {
                let gate = gated_handle.lock().await.switch_lock.clone();
                switches.push(gate.lock_owned().await);
            }
            let now_family = self.inner.thread_family(thread_id).await;
            if family_ids(&now_family) == family_ids(&family) {
                break (family, settings, switches);
            }
            attempts += 1;
            if attempts >= MOVE_FAMILY_ATTEMPTS {
                return Err(ManagerError::Conflict(
                    "The thread's side chats or subagents kept changing. Try the move again."
                        .into(),
                ));
            }
        };
        let now = self.now();
        {
            let record = handle.lock().await;
            if record.closed {
                return Err(ManagerError::NotFound(format!(
                    "thread {thread_id} is closed"
                )));
            }
            if record.meta.parent_thread_id.is_some() || record.meta.side_chat_of.is_some() {
                return Err(ManagerError::Refused {
                    message: "A subagent or side chat moves with the thread it belongs to.".into(),
                    hint: Some("Move the parent thread instead.".into()),
                });
            }
            if same_folder(&record.meta.workspace_path, project_path) {
                return Err(ManagerError::InvalidRequest(
                    "the thread already runs in that project".into(),
                ));
            }
            if let Some(message) = record.move_refusal() {
                return Err(ManagerError::Refused {
                    message: message.into(),
                    hint: None,
                });
            }
        }
        for (_, child) in &family {
            let record = child.lock().await;
            if record.closed {
                continue;
            }
            if let Some(reason) = record.move_refusal() {
                let kind = if record.meta.side_chat_of.is_some() {
                    "A side chat"
                } else {
                    "A subagent"
                };
                return Err(ManagerError::Refused {
                    message: format!("{kind} of this thread is busy: {reason}"),
                    hint: Some(format!(
                        "{kind} moves with its thread. Open \"{}\" to see it.",
                        record.meta.title
                    )),
                });
            }
        }

        let folder = self.inner.pass_on_restore(&handle).await?;
        let (summary, mut ended) = {
            let mut record = handle.lock().await;
            self.inner.apply_move(&mut record, project_path).await?
        };
        // Every child was checked above under its gates, so only a journal
        // write can fail here. Moving the children is best effort: the parent
        // has already moved, so a child that cannot be written is logged and
        // keeps its old folder (its next turn still runs there).
        for (child_id, child) in &family {
            let mut record = child.lock().await;
            if record.closed || same_folder(&record.meta.workspace_path, project_path) {
                continue;
            }
            match self.inner.apply_move(&mut record, project_path).await {
                Ok((_, sessions)) => ended.extend(sessions),
                Err(error) => {
                    tracing::warn!(thread_id = %child_id, %error, "a child thread could not move with its parent");
                }
            }
        }
        drop(folder);
        tracing::info!(%thread_id, children = family.len(), at = %now, "thread moved to another project");
        // Every gate is held through these shutdowns, so no next session can
        // start beside one being ended.
        for session in ended {
            if let Err(error) = session.lock().await.shutdown().await {
                tracing::warn!(%thread_id, %error, "a session could not be shut down during a thread move");
            }
        }
        Ok(summary)
    }

    /// Stops treating a chat as a chat: its folder has become a project.
    ///
    /// Nothing moves on disk and the session keeps running in the same
    /// folder, so this is allowed while a turn runs.
    pub async fn turn_chat_into_project(
        &self,
        thread_id: &ThreadId,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        if record.closed {
            return Err(ManagerError::NotFound(format!(
                "thread {thread_id} is closed"
            )));
        }
        chat_of_its_own(&record)?;
        let previous_imported = record.meta.imported.clone();
        let previous_forked = record.meta.forked_from.clone();
        record.meta.chat = false;
        // The chat's folder is the project now, whatever an import or a fork
        // once grouped it under.
        clear_saved_project(&mut record.meta);
        match self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
            Ok((summary, _)) => Ok(summary),
            Err(error) => {
                record.meta.chat = true;
                record.meta.imported = previous_imported;
                record.meta.forked_from = previous_forked;
                Err(error)
            }
        }
    }

    /// The folder a chat thread runs in and the host it runs on, for
    /// registering the folder as a project.
    pub async fn chat_folder(
        &self,
        thread_id: &ThreadId,
    ) -> Result<(String, HostId), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let record = handle.lock().await;
        if record.closed {
            return Err(ManagerError::NotFound(format!(
                "thread {thread_id} is closed"
            )));
        }
        chat_of_its_own(&record)?;
        Ok((record.meta.workspace_path.clone(), record.meta.host.clone()))
    }

    /// Asks a side question: forks `thread_id` at `turn_id` (by default its
    /// latest finished turn, as T3 does) into a side chat nested under it and
    /// sends `question` there.
    ///
    /// The parent is only read and may keep working. A side chat of a side
    /// chat is refused: ask in the thread itself.
    pub async fn start_side_chat(
        &self,
        thread_id: &ThreadId,
        turn_id: Option<&TurnId>,
        question: &str,
    ) -> Result<ForkedThread, ManagerError> {
        self.start_side_chat_once(thread_id, turn_id, question, None)
            .await
    }

    /// Compare the journaled request even for a caller who joined a
    /// start in flight. Never acknowledge another question as delivered.
    pub(crate) async fn side_start_matches(
        &self,
        thread: &ThreadId,
        id: &str,
        print: [u8; 32],
    ) -> bool {
        let Ok(handle) = self.read_handle(thread).await else {
            return false;
        };
        let record = handle.read().await;
        record.meta.start_id.as_deref() == Some(id)
            && record.meta.restart.side_question == Some(print)
    }

    pub(crate) async fn start_side_chat_once(
        &self,
        thread_id: &ThreadId,
        turn_id: Option<&TurnId>,
        question: &str,
        side_start: Option<(String, [u8; 32])>,
    ) -> Result<ForkedThread, ManagerError> {
        let question = rein_protocol::trim_message(question);
        if question.is_empty() {
            return Err(ManagerError::InvalidRequest(
                "a side question cannot be empty".into(),
            ));
        }
        if question.chars().count() > MAX_SIDE_QUESTION_CHARS {
            return Err(ManagerError::InvalidRequest(format!(
                "a side question is at most {MAX_SIDE_QUESTION_CHARS} characters"
            )));
        }
        let gate = {
            let handle = self.inner.handle(thread_id).await?;
            let record = handle.lock().await;
            if record.meta.side_chat_of.is_some() {
                return Err(ManagerError::Refused {
                    message: "A side chat cannot have side chats of its own.".into(),
                    hint: Some("Ask the question here, or in the main thread.".into()),
                });
            }
            record.switch_lock.clone()
        };
        let turn_id = match turn_id {
            Some(turn_id) => turn_id.clone(),
            None => self.inner.latest_finished_turn(thread_id).await?,
        };
        // The parent's switch gate is held while the side chat is made, so a
        // move of the parent either finds it or runs before it and has it copy
        // the new folder: the side chat never stays behind in the old one.
        let parent_gate = gate.lock_owned().await;
        let title = side_chat_title(question);
        // A side chat this question already made but never reached (its first
        // send failed) is asked in again, so a retry never leaves a second,
        // empty side chat beside it. There is no way to remove a thread, so
        // the half-made one is finished instead of abandoned.
        let (side_id, forked_summary) = match self
            .inner
            .unasked_side_chat(thread_id, &turn_id, &title)
            .await
        {
            Some(side_id) => (side_id, None),
            None => {
                let forked = self
                    .fork_thread_as(thread_id, &turn_id, Some(title))
                    .await?;
                (forked.thread_id, Some(forked.summary))
            }
        };
        // Marked before the gate opens: an identical ask racing this one
        // finds the side chat taken and forks its own, rather than sending
        // the question here a second time.
        let asking = AskingSideChat::mark(&self.inner, &side_id);
        drop(parent_gate);
        #[cfg(test)]
        self.inner.pause_side_chat_send().await;
        // A failed send can leave a copy whose source turn was edited
        // away before the person tried again. Check the parent, not the
        // copy, and keep another cut out until the retry is journaled.
        let retry_guard = if forked_summary.is_none() {
            let guard = self.inner.rewind_lock.lock().await;
            let turns = self
                .inner
                .journal
                .read_turns_for(thread_id, crate::journal::TurnRead::Outline)
                .await
                .map_err(|error| ManagerError::Internal(error.to_string()))?;
            if !turns
                .iter()
                .any(|turn| turn.turn_id == turn_id && turn.forkable())
            {
                return Err(ManagerError::Refused {
                    message: "The message this side question was about is no longer in the thread."
                        .into(),
                    hint: Some("Ask from a message that is still in the thread.".into()),
                });
            }
            Some(guard)
        } else {
            None
        };
        let sent = self
            .send_message_with_work(
                &side_id,
                question.to_owned(),
                Vec::new(),
                SendWork {
                    mode: SendMode::Queue,
                    side_start,
                    ..SendWork::default()
                },
            )
            .await;
        drop(retry_guard);
        // Sent, the side chat holds its question; failed, a retry may reuse it.
        drop(asking);
        sent?;
        let summary = match (self.thread_summary(&side_id).await, forked_summary) {
            (Some(summary), _) | (None, Some(summary)) => summary,
            (None, None) => {
                return Err(ManagerError::NotFound(format!(
                    "thread {side_id} not found"
                )));
            }
        };
        Ok(ForkedThread {
            thread_id: side_id,
            summary,
        })
    }

    /// Records the newest linked pull request's last read state, publishing
    /// the row only when what it shows changed.
    pub async fn set_thread_pull_request(
        &self,
        thread_id: &ThreadId,
        brief: Option<rein_protocol::ThreadPullRequestBrief>,
    ) {
        let Ok(handle) = self.inner.handle(thread_id).await else {
            return;
        };
        let mut record = handle.lock().await;
        // A brief with no read keeps what an earlier read of the same PR said.
        let brief = brief.map(|mut brief| {
            if brief.state.is_none()
                && let Some(known) = record.pull_request.as_ref()
                && known.number == brief.number
                && known.repo == brief.repo
            {
                brief.state = known.state;
                brief.checks = known.checks;
                brief.web_url = known.web_url.clone();
            }
            brief
        });
        if record.closed || record.pull_request.as_deref() == brief.as_ref() {
            return;
        }
        let previous = std::mem::replace(&mut record.pull_request, brief.map(Box::new));
        if let Err(error) = self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
            tracing::warn!(%thread_id, %error, "could not publish a pull request's state");
            record.pull_request = previous;
        }
    }
}

/// A side chat a side question is being sent to; the mark clears when this
/// drops, after the send succeeds or fails or the request is cancelled.
struct AskingSideChat<'a> {
    inner: &'a Inner,
    thread_id: ThreadId,
}

impl<'a> AskingSideChat<'a> {
    fn mark(inner: &'a Inner, thread_id: &ThreadId) -> Self {
        inner
            .side_chats_asking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread_id.clone());
        Self {
            inner,
            thread_id: thread_id.clone(),
        }
    }
}

impl Drop for AskingSideChat<'_> {
    fn drop(&mut self) {
        self.inner
            .side_chats_asking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.thread_id);
    }
}

impl Inner {
    /// A side chat of `parent_id` titled `title` and forked at `turn_id` that
    /// holds nothing of its own: its question never reached it, and no other
    /// ask is sending it one now. Its journal
    /// still ends at the copied turn, and nothing runs or waits in it.
    async fn unasked_side_chat(
        &self,
        parent_id: &ThreadId,
        turn_id: &TurnId,
        title: &str,
    ) -> Option<ThreadId> {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        for handle in handles {
            let candidate = {
                let record = handle.lock().await;
                let meta = &record.meta;
                let unasked = !record.closed
                    && meta.start_id.is_none()
                    && !self.side_chat_asking(&meta.thread_id)
                    && meta.side_chat_of.as_ref() == Some(parent_id)
                    && meta.title == title
                    && meta
                        .forked_from
                        .as_ref()
                        .is_some_and(|origin| &origin.turn_id == turn_id)
                    && record.active.is_none()
                    && meta.queued.is_empty()
                    && meta.claimed.is_empty();
                unasked.then(|| meta.thread_id.clone())
            };
            let Some(candidate) = candidate else {
                continue;
            };
            let last = self
                .journal
                .read_turns_for(&candidate, crate::journal::TurnRead::Outline)
                .await
                .ok()
                .and_then(|turns| turns.last().map(|turn| turn.turn_id.clone()));
            if last.as_ref() == Some(turn_id) {
                return Some(candidate);
            }
        }
        None
    }

    /// The newest turn of `thread_id` a fork can copy: one the journal saw
    /// finish, never the turn that is running now.
    async fn latest_finished_turn(&self, thread_id: &ThreadId) -> Result<TurnId, ManagerError> {
        let active = {
            let handle = self.handle(thread_id).await?;
            let record = handle.lock().await;
            record.active.as_ref().map(|active| active.turn_id.clone())
        };
        let turns = self
            .journal
            .read_turns_for(thread_id, crate::journal::TurnRead::Outline)
            .await
            .map_err(|error| ManagerError::Internal(error.to_string()))?;
        turns
            .iter()
            .rev()
            .find(|turn| turn.forkable() && active.as_ref() != Some(&turn.turn_id))
            .map(|turn| turn.turn_id.clone())
            .ok_or_else(|| ManagerError::Refused {
                message: "This thread has no finished turn to ask about yet.".into(),
                hint: Some("Wait for the first reply, then ask your side question.".into()),
            })
    }

    /// Whether a side question is being sent to `thread_id` right now.
    fn side_chat_asking(&self, thread_id: &ThreadId) -> bool {
        self.side_chats_asking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(thread_id)
    }

    /// Waits between a side question's choice of side chat and its send,
    /// when a test installed a hold.
    #[cfg(test)]
    async fn pause_side_chat_send(&self) {
        let pause = self
            .side_chat_send_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(pause) = pause {
            pause.appended.notify_one();
            pause.resume.notified().await;
        }
    }

    /// Waits between a move's read of the family and its gates, when a test
    /// installed a hold.
    #[cfg(test)]
    async fn pause_move_family(&self) {
        let pause = self
            .move_family_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(pause) = pause {
            pause.appended.notify_one();
            pause.resume.notified().await;
        }
    }

    /// Every open thread nested under `thread_id`: its side chats and
    /// subagents, and theirs, in no particular order.
    pub(super) async fn thread_family(
        &self,
        thread_id: &ThreadId,
    ) -> Vec<(ThreadId, ThreadHandle)> {
        let mut links = HashMap::<ThreadId, Vec<ThreadHandle>>::new();
        {
            let threads = self.threads.lock().await;
            for handle in threads.values() {
                if let Some(owner) = &handle.membership.owner {
                    links.entry(owner.clone()).or_default().push(handle.clone());
                }
            }
        }
        let mut family = Vec::new();
        let mut owners = vec![thread_id.clone()];
        while let Some(owner) = owners.pop() {
            for handle in links.remove(&owner).unwrap_or_default() {
                let record = handle.read().await;
                if record.closed || record.meta.thread_id == *thread_id {
                    continue;
                }
                let id = record.meta.thread_id.clone();
                drop(record);
                owners.push(id.clone());
                family.push((id, handle));
            }
        }
        family
    }

    /// Points one checked record at `project_path`, journals it with a
    /// `ThreadMoved` divider and returns its summary and the sessions to end.
    async fn apply_move(
        &self,
        record: &mut ThreadRecord,
        project_path: &str,
    ) -> Result<(ThreadSummary, Vec<SharedSession>), ManagerError> {
        let thread_id = record.meta.thread_id.clone();
        let from = record.meta.workspace_path.clone();
        let previous = record.clone_for_switch();
        let previous_linked = record.linked_worktree;
        let previous_branch = record.branch.clone();
        record.meta.workspace_path = project_path.to_owned();
        // The thread no longer owns the checkout or chat folder it leaves.
        record.meta.chat = false;
        record.meta.moves.project = None;
        record.meta.worktree = None;
        record.meta.worktree_identity = None;
        record.meta.checkout = None;
        record.meta.on_pull_request = crate::worktrees::git::is_held(Path::new(project_path));
        record.linked_worktree =
            crate::worktrees::git::is_linked_worktree(std::path::Path::new(project_path));
        record.branch = None;
        // The provider's conversation lives with the old folder; the next
        // session starts fresh there and receives the history instead.
        record.meta.resume_id = None;
        record.meta.agent_fingerprint = None;
        record.meta.handoff_pending = true;
        if matches!(
            record.meta.pending_rewind,
            Some(rein_protocol::PendingRewind::Native { .. })
        ) {
            record.meta.pending_rewind = Some(rein_protocol::PendingRewind::Handoff);
        }
        if let Some(imported) = record.meta.imported.as_mut() {
            imported.native_resume = false;
        }
        if let Some(forked) = record.meta.forked_from.as_mut() {
            forked.native_fork = false;
        }
        // An import's or a fork's saved grouping named the project it came
        // from; the thread now runs in the new project's own folder.
        clear_saved_project(&mut record.meta);
        // A late write from the session being left names the old
        // generation and is refused.
        record.meta.switch_generation = record.meta.switch_generation.saturating_add(1);
        record.session_settings = None;
        record.session_model = None;
        record.context_window = None;
        record.meta.context = None;
        let wire = vec![Event::ThreadMoved {
            thread_id,
            from,
            to: project_path.to_owned(),
        }];
        let summary = match self.emit(record, Vec::new(), wire).await {
            Ok((summary, _)) => summary,
            Err(error) => {
                previous.restore(record);
                record.linked_worktree = previous_linked;
                record.branch = previous_branch;
                return Err(error);
            }
        };
        let generation = match &record.session {
            SessionSlot::Live { generation, .. } => Some(*generation),
            SessionSlot::None | SessionSlot::Starting(_) => None,
        };
        let mut ended: Vec<SharedSession> = generation
            .and_then(|generation| record.detach_session(generation))
            .into_iter()
            .collect();
        ended.extend(
            std::mem::take(&mut record.dying_sessions)
                .into_values()
                .map(|dying| dying.session),
        );
        Ok((summary, ended))
    }

    /// Ends one regeneration: clears the flag and applies the title unless a
    /// rename landed since it started.
    async fn finish_title_regeneration(
        &self,
        thread_id: &ThreadId,
        epoch: u64,
        generated: Result<String, TextGenerationError>,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.handle(thread_id).await?;
        let mut record = handle.lock().await;
        record.title_generating = false;
        let failure = match generated {
            Ok(title) if record.rename_epoch == epoch => {
                record.meta.title = title;
                record.meta.title_source = TitleSource::Generated;
                None
            }
            // The person renamed the thread meanwhile: their name stays.
            Ok(_) => None,
            Err(error) => Some(error),
        };
        let (summary, _) = self.emit(&mut record, Vec::new(), Vec::new()).await?;
        match failure {
            None => Ok(summary),
            Some(TextGenerationError::Disabled) => Err(ManagerError::Refused {
                message: "The title model is Off.".into(),
                hint: Some("Pick a title model in Settings → Threads, then try again.".into()),
            }),
            Some(error) => {
                let proto = error.into_proto();
                Err(ManagerError::Refused {
                    message: format!("No new title was written: {}", proto.message),
                    hint: proto.hint,
                })
            }
        }
    }
}

/// Refuses **Turn into project** for anything but a chat of its own.
///
/// A side chat or a subagent shares its parent's folder and moves with it, so
/// turning only it into a project would split it from its parent.
fn chat_of_its_own(record: &ThreadRecord) -> Result<(), ManagerError> {
    if record.meta.side_chat_of.is_some() || record.meta.parent_thread_id.is_some() {
        return Err(ManagerError::Refused {
            message: "A side chat or subagent belongs to its thread's folder.".into(),
            hint: Some("Turn the thread it belongs to into a project instead.".into()),
        });
    }
    if !record.meta.chat {
        return Err(ManagerError::InvalidRequest(
            "only a chat can become a project".into(),
        ));
    }
    Ok(())
}

/// Forgets the project an import or a fork was grouped under.
///
/// That grouping (`project_path`) is only kept while it differs from the
/// folder the thread runs in; once the thread runs in a project's own folder,
/// the folder is the project, and its summary, rows and alerts follow it.
fn clear_saved_project(meta: &mut crate::journal::ThreadMeta) {
    if let Some(imported) = meta.imported.as_mut() {
        imported.project_path = None;
    }
    if let Some(forked) = meta.forked_from.as_mut() {
        forked.project_path = None;
    }
}

/// Whether two folder strings name the same folder, ignoring a trailing
/// separator.
///
/// A Windows path (a drive letter or a `\\server` share) is compared like
/// Windows does, without case and with either slash, so `C:\Work\App` and
/// `c:/work/app/` are one folder. Every other path is compared exactly. The
/// shape decides, not the platform this daemon runs on, so a check reads the
/// same everywhere; the UI's `sameFolder` follows the same rule.
pub(crate) fn same_folder(left: &str, right: &str) -> bool {
    folder_key(left) == folder_key(right)
}

fn folder_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if is_windows_path(trimmed) {
        crate::terminal::shells::windows_path_key(trimmed)
    } else {
        trimmed.to_owned()
    }
}

fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    drive || path.starts_with("\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_chat_is_titled_by_its_question() {
        assert_eq!(
            side_chat_title("\n  why is CI red?\nmore"),
            "why is CI red?"
        );
        let long = "a".repeat(200);
        let title = side_chat_title(&long);
        assert_eq!(title.chars().count(), SIDE_TITLE_CHARS);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn each_refusal_names_its_own_reason() {
        let running = move_refusal(true, 0, false, false, 0, false).expect("running");
        let parked = move_refusal(false, 0, true, false, 0, false).expect("parked");
        let starting = move_refusal(false, 0, false, false, 0, true).expect("starting");
        assert!(running.contains("turn is running"), "{running}");
        assert!(parked.contains("parked"), "{parked}");
        assert!(!parked.contains("turn is running"), "{parked}");
        assert!(starting.contains("starting"), "{starting}");
        assert!(!starting.contains("turn is running"), "{starting}");
    }

    #[test]
    fn a_running_turn_refuses_a_move() {
        assert!(move_refusal(true, 0, false, false, 0, false).is_some());
        assert!(move_refusal(false, 1, false, false, 0, false).is_some());
        assert!(move_refusal(false, 0, true, false, 0, false).is_some());
        assert!(move_refusal(false, 0, false, true, 0, false).is_some());
        assert!(move_refusal(false, 0, false, false, 1, false).is_some());
        assert!(move_refusal(false, 0, false, false, 0, true).is_some());
        assert!(move_refusal(false, 0, false, false, 0, false).is_none());
    }

    #[test]
    fn folders_compare_without_a_trailing_separator() {
        assert!(same_folder("/work/app/", "/work/app"));
        assert!(!same_folder("/work/app", "/work/api"));
    }

    #[test]
    fn windows_folders_compare_without_case() {
        assert!(same_folder("C:\\Work\\App", "c:/work/app/"));
        assert!(same_folder(
            "\\\\server\\Share\\App\\",
            "\\\\SERVER\\share\\app"
        ));
        assert!(!same_folder("C:\\Work\\App", "C:\\Work\\Api"));
        // A Unix path keeps its case: two folders can differ only by it.
        assert!(!same_folder("/work/App", "/work/app"));
    }
}
