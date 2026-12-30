//! Inspect saved conversations without handing work to the ticker, the
//! supervisor or any of the restart drivers (ADR-302).
use super::*;
use rein_protocol::{DamagedThread, ResponseBody, SeqEvent};
use sqlx::Row as _;

impl Inner {
    pub(super) fn restored_record(
        &self,
        meta: ThreadMeta,
        state: ThreadState,
        branch: Option<String>,
        linked_worktree: bool,
    ) -> ThreadRecord {
        ThreadRecord {
            file_rewind: Arc::clone(&self.file_rewind),
            linked_worktree,
            meta,
            state,
            active: None,
            last_turn_id: None,
            next_receipt: None,
            session: SessionSlot::None,
            session_gen: 0,
            session_idle: None,
            retiring: None,
            force_stopping: None,
            memory_epoch: 0,
            compaction: crate::compaction::ThreadCompaction::default(),
            nudge: nudge::NudgeState::default(),
            instruction_channel: None,
            instruction_notice_fp: None,
            started_generation: None,
            resumed_with: None,
            handoff_satisfied_by: None,
            history_rejected: None,
            pump: None,
            pending_approvals: BTreeMap::new(),
            native_subagent_turns: HashMap::new(),
            native_live: HashMap::new(),
            native_scrubs: Default::default(),
            native_orphans: Vec::new(),
            ended_crons: None,
            stopped_since_turn: false,
            retrying_stop: false,
            dropped_approvals: Vec::new(),
            withdrawn_answers: VecDeque::new(),
            closed_tools: HashSet::new(),
            peer_bound: None,
            pending_secrets: BTreeMap::new(),
            last_signature: None,
            last_published: None,
            last_steer_ready: false,
            awaiting_steers: Vec::new(),
            shown_steers: Vec::new(),
            restart_steer: None,
            quiet_since_epoch: None,
            transport_error_reported: None,
            queue_revision: 0,
            held_promotions: Vec::new(),
            workless_failures: 0,
            transport_report: None,
            dying_sessions: BTreeMap::new(),
            #[cfg(test)]
            dying_notify: Arc::new(tokio::sync::Notify::new()),
            scheduled_limit: None,
            resume_at: None,
            limit: None,
            advertised_efforts: None,
            controls_version: 0,
            controls_refresh_queued: Arc::new(AtomicBool::new(false)),
            model_change_pending: false,
            level_reconcile: None,
            agent_facts: None,
            efforts_source: Arc::clone(&self.reported_efforts),
            mcp_token_revoked: false,
            session_settings: None,
            session_model: None,
            settings_lock: Arc::new(Mutex::new(())),
            switch_lock: Arc::new(Mutex::new(())),
            ttft_ms: None,
            context_window: None,
            branch,
            restored_parked: false,
            closed: false,
            waits: crate::thread_waits::ThreadWaits::default(),
            title_generating: false,
            suggested_prompt: None,
            goal_skip_turn: None,
            goal_held: false,
            goal_released_at: None,
            goal_resuming: false,
            goal_restart_check: false,
            attachment_prompt: None,
            queue_waiting: Arc::new(AtomicBool::new(false)),
            rename_epoch: 0,
            pull_request: None,
        }
    }
}

fn failure(error: impl std::fmt::Display) -> ManagerError {
    tracing::warn!(%error,"could not read saved conversation");
    ManagerError::Conflict(
        "The saved conversation still cannot be read. Its data has been kept.".into(),
    )
}

/// The row key alone cannot establish whose message is in the payload.
fn belongs_to(event: &Event, id: &ThreadId) -> bool {
    match event {
        Event::ThreadUpserted(summary) => &summary.thread_id == id,
        Event::HarnessSwitched { thread_id, .. }
        | Event::ThreadMoved { thread_id, .. }
        | Event::TurnStarted { thread_id, .. }
        | Event::MessageDelta { thread_id, .. }
        | Event::ItemCompleted { thread_id, .. }
        | Event::ToolCall { thread_id, .. }
        | Event::Plan { thread_id, .. }
        | Event::ApprovalRequested { thread_id, .. }
        | Event::ApprovalResolved { thread_id, .. }
        | Event::GuestRequested { thread_id, .. }
        | Event::GuestRequestResolved { thread_id, .. }
        | Event::TurnCompleted { thread_id, .. }
        | Event::ThreadRewound { thread_id, .. }
        | Event::RewindFellBack { thread_id, .. }
        | Event::AgentStateChanged { thread_id, .. }
        | Event::UsageLimitHit { thread_id, .. }
        | Event::SystemNotice { thread_id, .. }
        | Event::Error {
            thread_id: Some(thread_id),
            ..
        }
        | Event::MemoryChanged {
            thread_id: Some(thread_id),
            ..
        }
        | Event::SubagentSpawned {
            parent_thread_id: thread_id,
            ..
        }
        | Event::SubagentUpdated {
            parent_thread_id: thread_id,
            ..
        }
        | Event::SubagentFinished {
            parent_thread_id: thread_id,
            ..
        }
        | Event::NativeSubagentUpdated { thread_id, .. }
        | Event::CompactionRecorded { thread_id, .. }
        | Event::CompactionUpdated { thread_id, .. }
        | Event::SecretRequested { thread_id, .. }
        | Event::SecretRequestResolved { thread_id, .. } => thread_id == id,
        _ => true,
    }
}

fn reason(row: &crate::journal::QuarantinedThread) -> (&'static str, &'static str) {
    if row.lifecycle_error {
        (
            "lifecycle",
            "The saved history of this thread could not be read.",
        )
    } else if row.queued.is_none() {
        ("queue", "The queue of unsent messages could not be read.")
    } else if row.claimed.is_none() {
        (
            "claims",
            "The delivery status of queued messages could not be read.",
        )
    } else {
        (
            "metadata",
            "The saved settings or pending work of this thread could not be read.",
        )
    }
}

impl ThreadManager {
    pub(super) fn recovered(
        &self,
    ) -> std::sync::RwLockReadGuard<'_, HashMap<ThreadId, ThreadHandle>> {
        self.inner
            .recovered
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// A validated history has no live workspace until the next startup.
    pub(crate) fn is_recovered_history(&self, id: &ThreadId) -> bool {
        self.recovered().contains_key(id)
    }

    fn damaged_rows(&self) -> impl Iterator<Item = &crate::journal::QuarantinedThread> {
        self.inner
            .quarantined
            .get()
            .into_iter()
            .chain(self.inner.supervisor_only.get())
            .flat_map(|rows| rows.values())
    }

    /// Also those held only because their supervisor's record is damaged.
    pub(super) fn publish_damaged_count(&self, recovered: &HashMap<ThreadId, ThreadHandle>) {
        let held = self.damaged_rows().count().saturating_sub(recovered.len());
        self.inner
            .damaged_count
            .send_replace(u32::try_from(held).unwrap_or(u32::MAX));
    }

    pub(crate) fn damaged_count(&self) -> u32 {
        *self.inner.damaged_count.borrow()
    }

    pub(crate) fn watch_damaged_count(&self) -> tokio::sync::watch::Receiver<u32> {
        self.inner.damaged_count.subscribe()
    }

    fn damaged(&self, id: &ThreadId) -> Result<&crate::journal::QuarantinedThread, ManagerError> {
        self.inner
            .quarantined
            .get()
            .and_then(|rows| rows.get(id))
            .or_else(|| self.inner.supervisor_only.get()?.get(id))
            .filter(|_| !self.recovered().contains_key(id))
            .ok_or_else(|| ManagerError::NotFound("This thread is not awaiting recovery.".into()))
    }

    fn damage_reason(
        &self,
        row: &crate::journal::QuarantinedThread,
    ) -> (&'static str, &'static str) {
        if self
            .inner
            .supervisor_only
            .get()
            .is_some_and(|held| held.contains_key(&row.id))
        {
            (
                "supervisor",
                "The child’s saved supervisor record is unreadable. You can recover its history, but its work stays on hold.",
            )
        } else {
            reason(row)
        }
    }

    fn recovery_pool(&self) -> Result<&sqlx::SqlitePool, ManagerError> {
        self.inner.journal.recovery_reader().ok_or_else(|| {
            ManagerError::Unsupported("This journal cannot inspect saved threads.".into())
        })
    }

    pub(super) async fn read_handle(&self, id: &ThreadId) -> Result<ThreadHandle, ManagerError> {
        if let Some(record) = self.recovered().get(id).cloned() {
            return Ok(record);
        }
        self.inner.handle(id).await
    }

    pub(crate) async fn damaged_threads(
        &self,
        tasks: &crate::schedules::ScheduleService,
    ) -> Result<Vec<DamagedThread>, ManagerError> {
        if self.damaged_count() == 0 {
            return Ok(Vec::new());
        }
        let mut schedules = tasks.held_by_thread().await;
        let mut known = true;
        if let Some(meter) = self.meter() {
            match meter.live_schedules().await {
                Ok(live) => {
                    for schedule in live {
                        *schedules.entry(schedule.thread_id).or_default() += 1;
                    }
                }
                Err(_) => known = false,
            }
        }
        self.recovery_list(known.then_some(schedules)).await
    }

    pub(super) async fn recovery_list(
        &self,
        schedules: Option<HashMap<ThreadId, u32>>,
    ) -> Result<Vec<DamagedThread>, ManagerError> {
        let pool = self.recovery_pool()?;
        // A filtered list of live watches would report zero for a thread
        // whose only watch had an unreadable grant or timestamp.
        let watches = sqlx::query(&format!(
            "SELECT {} FROM daemon_pr_watches",
            crate::journal::PR_WATCH_COLUMNS
        ))
        .fetch_all(pool)
        .await
        .ok()
        .and_then(|rows| {
            let mut counts: HashMap<String, Option<u32>> = HashMap::new();
            for row in rows {
                let id: String = row.try_get("thread_id").ok()?;
                let count = counts.entry(id).or_insert(Some(0));
                *count = if crate::journal::pr_watch_from_row(row).is_err() {
                    None
                } else {
                    count.and_then(|n| n.checked_add(1))
                };
            }
            Some(counts)
        });
        let mut result = Vec::new();
        let children = sqlx::query_as::<_, (String, i64)>(
            "SELECT owner, COUNT(*) FROM (
                 SELECT COALESCE(parent_thread_id, side_chat_of) AS owner FROM daemon_threads
             ) WHERE owner IS NOT NULL GROUP BY owner",
        )
        .fetch_all(pool)
        .await
        .ok()
        .map(|counts| counts.into_iter().collect::<HashMap<_, _>>());
        for row in self.damaged_rows() {
            let id = &row.id;
            if self.recovered().contains_key(id) {
                continue;
            }
            let (code, message) = self.damage_reason(row);
            let last_activity = sqlx::query_scalar::<_, String>(
                "SELECT json_extract(event_json, '$.last_activity')
                   FROM daemon_wire_events WHERE thread_id = ?
                    AND CASE WHEN json_valid(event_json)
                        THEN json_extract(event_json, '$.type') = 'thread_upserted'
                          AND json_type(event_json, '$.last_activity') = 'text' END
                  ORDER BY seq DESC LIMIT 1",
            )
            .bind(id.as_str())
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok());
            result.push(DamagedThread {
                thread_id: id.clone(),
                title: row.title.clone(),
                project_path: row.project.as_ref().ok().cloned().flatten(),
                workspace_path: row.workspace.clone(),
                last_activity,
                reason: code.into(),
                message: message.into(),
                queued: row
                    .queued
                    .zip(row.claimed)
                    .and_then(|(a, b)| u32::try_from(a.saturating_add(b)).ok()),
                children: children.as_ref().and_then(|counts| {
                    u32::try_from(counts.get(id.as_str()).copied().unwrap_or(0)).ok()
                }),
                watches: watches
                    .as_ref()
                    .and_then(|counts| counts.get(id.as_str()).copied().unwrap_or(Some(0))),
                schedules: schedules
                    .as_ref()
                    .map(|counts| counts.get(id).copied().unwrap_or(0)),
            });
        }
        result.sort_by(|a, b| {
            b.last_activity
                .cmp(&a.last_activity)
                .then_with(|| a.thread_id.as_str().cmp(b.thread_id.as_str()))
        });
        Ok(result)
    }

    pub(crate) async fn export_damaged_thread(
        &self,
        id: &ThreadId,
        after: u64,
    ) -> Result<ResponseBody, ManagerError> {
        use futures::TryStreamExt as _;
        let held = self.damaged(id)?;
        let mut rows = sqlx::query(
            "SELECT seq, event_json FROM daemon_wire_events
              WHERE thread_id = ? AND seq > ? ORDER BY seq LIMIT 129",
        )
        .bind(id.as_str())
        .bind(i64::try_from(after).unwrap_or(i64::MAX))
        .fetch(self.recovery_pool()?);
        let mut events = Vec::new();
        let mut next_seq = after;
        let mut bytes = 0;
        let mut more = false;
        let mut missing = Vec::new();
        while let Some(row) = rows.try_next().await.map_err(failure)? {
            let seq = row.try_get::<i64, _>("seq").map_err(failure)? as u64;
            let raw = row.try_get::<&str, _>("event_json").ok();
            let size = raw.map_or(0, str::len);
            if events.len() + missing.len() >= 128 || (bytes > 0 && bytes + size > 1024 * 1024) {
                more = true;
                break;
            }
            next_seq = seq;
            bytes += size;
            match raw.and_then(|raw| serde_json::from_str::<Event>(raw).ok()) {
                Some(event) if belongs_to(&event, id) => events.push(SeqEvent { seq, event }),
                _ => missing.push(seq),
            }
        }
        let mut note = self.damage_reason(held).1.to_owned();
        if !missing.is_empty() {
            note.push_str(&format!(
                " Unreadable or mismatched event sequences {missing:?} were omitted."
            ));
        }
        Ok(ResponseBody::DamagedThreadExport {
            omitted_count: Some(missing.len() as u32),
            events,
            next_seq,
            more,
            note,
        })
    }

    pub(crate) async fn retry_damaged_thread(&self, id: &ThreadId) -> Result<(), ManagerError> {
        let held = self.damaged(id)?;
        let meta = crate::journal::retry_meta(self.recovery_pool()?, id)
            .await
            .map_err(failure)?;
        if meta.start_id != held.start_id
            || held
                .workspace
                .as_ref()
                .is_some_and(|path| path != &meta.workspace_path)
        {
            return Err(ManagerError::Conflict(
                "The identity of this saved conversation changed. Restart rein to reload it."
                    .into(),
            ));
        }
        let domain = self.inner.journal.read_domain(id).await.map_err(failure)?;
        let state = apply_all(ThreadState::new(meta.created_at), &domain);
        let mut cursor = 0;
        loop {
            let page = self
                .inner
                .journal
                .read_wire_page(id, cursor, 128, 1024 * 1024)
                .await
                .map_err(failure)?;
            if page
                .events
                .iter()
                .any(|wire| &wire.thread_id != id || !belongs_to(&wire.event, id))
            {
                return Err(failure("event owner does not match this conversation"));
            }
            if !page.more {
                break;
            }
            cursor = page
                .events
                .last()
                .filter(|event| event.seq > cursor)
                .ok_or_else(|| failure("empty recovery page"))?
                .seq;
        }
        // Publishing this handle to the live map would let a tick, a pending
        // stop or a schedule send work before the person had seen the thread.
        // The next normal startup attaches those services together.
        let record = self.inner.restored_record(meta, state, None, false);
        let handle = record_lock::ThreadCell::handle(record, &self.inner.write_gate);
        // Count and publish in insertion order. Two retries of the same
        // repair can finish together, but only one takes it off the list.
        let mut recovered = self
            .inner
            .recovered
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Vacant(entry) = recovered.entry(id.clone()) {
            entry.insert(handle);
            self.publish_damaged_count(&recovered);
        }
        Ok(())
    }
}
