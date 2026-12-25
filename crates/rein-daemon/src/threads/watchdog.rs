//! A turn whose provider goes silent ends (ADR-201).
//!
//! A provider can stop answering without ending the turn: a gateway holds the
//! request open, a retry never comes back, or an ACP agent leaves its prompt
//! unanswered after its last output. Nothing else ever settles such a turn, so
//! the thread stays Working, its queue never moves, and a parent, schedule or
//! workflow waiting on it waits forever.
//!
//! Each running turn has one request window, a plain value on its
//! [`ActiveTurn`] that the manager tick reads. It needs no timer task, so
//! nothing outlives the turn (t3code #41238 leaked a turn per request). The
//! window:
//!
//! - opens once the turn's prompt is on the wire;
//! - restarts on any sign of life from the provider (output, a tool call, a
//!   plan, usage, or the adapters' throttled [`HarnessEvent::Progress`] for
//!   every frame of the request they show nothing for: reasoning, a
//!   signature, a status or thinking-token report, a compaction);
//! - restarts on a provider retry notice with the announced delay added, and
//!   keeps the notice to fail with;
//! - is held open while a tool runs, while the provider reasons or compacts
//!   with nothing on the wire ([`HarnessEvent::Reasoning`] open: hidden,
//!   omitted or redacted thinking can last many minutes), an approval or a
//!   secret card waits for
//!   the person, a subagent of the provider runs, a Stop or force stop is in
//!   flight, or a usage limit pauses the thread, because then silence is
//!   expected;
//! - is restarted when the host slept: a tick that comes much later than its
//!   interval, by the monotonic or the wall clock, does not count as silence
//!   (t3code #39395).
//!
//! When a window expires, the turn is marked stalled and ended through the
//! force-stop path (interrupt, then end the agent's processes if it ignores
//! that), scoped to the stalled turn so a turn that replaced it is never
//! stopped for it. Its settlement reads `Failed` with the stall's own message,
//! not retryable, whatever the provider reported for the interrupt. A message
//! queued behind it then runs on a fresh session; when rein may not end the
//! agent's processes, the session is let go without them, so the next turn
//! still starts fresh instead of going to the process that stopped answering.

use super::*;

/// How long a provider may stay silent before its turn fails, by default.
pub(crate) const DEFAULT_STALL_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How much later than its interval a tick may come before the gap is taken
/// for host sleep (or a stalled daemon) rather than provider silence.
const SLEEP_SLACK: Duration = Duration::from_secs(10);

/// A turn's request window (see the module docs).
#[derive(Debug, Default)]
pub(super) struct RequestWindow {
    /// When the provider last showed life, on the manager's monotonic clock.
    /// `None` until the tick first sees the turn running.
    since: Option<Instant>,
    /// The wait the provider announced with its last retry, added to the
    /// window while that retry is the last word.
    grace: Duration,
    /// The provider's last retry notice, while nothing has followed it.
    retry: Option<rein_protocol::ProviderRetry>,
    /// The readings of the last check, to tell host sleep from silence.
    checked: Option<(Instant, DateTime<Utc>)>,
    /// The provider reasons or compacts with nothing on the wire.
    reasoning: bool,
}

/// What an event from the provider does to the request window.
enum Touch {
    /// A sign of life: the window restarts and any retry notice is over.
    Life,
    /// A retry notice: the window restarts with the delay added.
    Retry,
    /// A sign of life that also opens or closes a reasoning hold.
    Reasoning(bool),
    /// Says nothing about the running request.
    Nothing,
}

/// How `event` touches the request window. Exhaustive, so a new event kind
/// has to decide.
fn touch_of(event: &HarnessEvent) -> Touch {
    match event {
        HarnessEvent::ProviderRetry { .. } => Touch::Retry,
        HarnessEvent::Reasoning { open } => Touch::Reasoning(*open),
        // A steer is the person's, not the provider's (t3code #45928). The
        // others describe the session or the harness's background work, not
        // the request the turn waits on.
        HarnessEvent::SteerReceipt { .. }
        | HarnessEvent::CommandsAdvertised { .. }
        | HarnessEvent::ControlsChanged
        | HarnessEvent::PromptSuggestion { .. }
        | HarnessEvent::InstructionsDelivered { .. }
        | HarnessEvent::BackgroundWork { .. } => Touch::Nothing,
        HarnessEvent::SessionStarted { .. }
        | HarnessEvent::TextDelta { .. }
        | HarnessEvent::NativeTurnId { .. }
        | HarnessEvent::ToolCall { .. }
        | HarnessEvent::Plan { .. }
        | HarnessEvent::ApprovalRequested { .. }
        | HarnessEvent::ApprovalWithdrawn { .. }
        | HarnessEvent::NativeSubagent { .. }
        | HarnessEvent::Usage { .. }
        | HarnessEvent::ContextUsage { .. }
        | HarnessEvent::LimitHit { .. }
        | HarnessEvent::ProviderTurnStarted
        | HarnessEvent::ProviderTurnCompleted { .. }
        | HarnessEvent::TurnCompleted { .. }
        | HarnessEvent::Goal { .. }
        | HarnessEvent::Notice { .. }
        | HarnessEvent::ModelSwitched { .. }
        | HarnessEvent::ResumeGone { .. }
        | HarnessEvent::NativeHistoryRejected { .. }
        | HarnessEvent::Compaction { .. }
        | HarnessEvent::Error { .. }
        | HarnessEvent::TransportClosed { .. }
        | HarnessEvent::Progress => Touch::Life,
    }
}

impl RequestWindow {
    /// Applies one event from the turn's provider, read at `now`. Returns
    /// whether the retry shown on the turn changed.
    pub(super) fn observe(&mut self, event: &HarnessEvent, now: Instant) -> bool {
        let touch = touch_of(event);
        if let Touch::Reasoning(open) = touch {
            self.reasoning = open;
        }
        match touch {
            Touch::Nothing => false,
            Touch::Life | Touch::Reasoning(_) => {
                if self.since.is_some() {
                    self.since = Some(now);
                }
                self.grace = Duration::ZERO;
                self.retry.take().is_some()
            }
            Touch::Retry => {
                let HarnessEvent::ProviderRetry {
                    message,
                    attempt,
                    max_attempts,
                    delay_ms,
                } = event
                else {
                    return false;
                };
                self.since = Some(now);
                self.grace = Duration::from_millis(delay_ms.unwrap_or(0));
                // The request it retries is dead, and so is any reasoning
                // it held: the adapters send that edge first, and this is
                // the backstop when one does not (ADR-201).
                self.reasoning = false;
                let shown = rein_protocol::ProviderRetry {
                    message: message.clone(),
                    attempt: *attempt,
                    max_attempts: *max_attempts,
                };
                let changed = self.retry.as_ref() != Some(&shown);
                self.retry = Some(shown);
                changed
            }
        }
    }

    /// Whether the provider reasons or compacts with nothing on the wire.
    pub(super) fn reasoning(&self) -> bool {
        self.reasoning
    }

    /// The retry the turn shows, while one is the provider's last word.
    pub(super) fn retry_view(&self) -> Option<rein_protocol::ProviderRetry> {
        self.retry.clone()
    }

    /// One tick's look at the window. Returns whether it expired.
    ///
    /// `held` says silence is expected right now (see the module docs); the
    /// window then restarts. `interval` is the tick's own period, for the
    /// host-sleep check.
    pub(super) fn expired(
        &mut self,
        now: Instant,
        wall: DateTime<Utc>,
        window: Duration,
        interval: Duration,
        held: bool,
    ) -> bool {
        let slept = self.checked.is_some_and(|(mono, at)| {
            let mono_gap = now.saturating_duration_since(mono);
            let wall_gap = (wall - at).to_std().unwrap_or_default();
            mono_gap.max(wall_gap) > interval.saturating_add(SLEEP_SLACK)
        });
        self.checked = Some((now, wall));
        match self.since {
            Some(since) if !held && !slept => {
                now.saturating_duration_since(since) >= window.saturating_add(self.grace)
            }
            _ => {
                self.since = Some(now);
                false
            }
        }
    }

    /// What the turn fails with when its window expired.
    fn failure(&self, harness: HarnessKind, window: Duration) -> String {
        let who = crate::provider_switch::harness_label(harness);
        let minutes = (window.as_secs() / 60).max(1);
        let span = if minutes == 1 {
            "a minute".to_owned()
        } else {
            format!("{minutes} minutes")
        };
        match &self.retry {
            Some(retry) => format!(
                "{} Then nothing came back for {span}, so rein stopped the turn. Send the message again to retry.",
                sentence(&retry.message)
            ),
            None => format!(
                "{who} sent nothing for {span}, so rein stopped the turn. The provider or a gateway may not be responding. Send the message again to retry."
            ),
        }
    }
}

/// `text` as a sentence that ends with a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

impl ThreadRecord {
    /// Whether silence from the running turn's provider is expected now.
    pub(super) fn request_window_held(&self) -> bool {
        let Some(active) = self.active.as_ref() else {
            return true;
        };
        !active.dispatch.is_on_the_wire()
            || active.dispatch.stopping.load(Ordering::SeqCst)
            || active.stalled.is_some()
            || !active.tools.is_empty()
            || active.window.reasoning()
            || !self.pending_approvals.is_empty()
            || !self.pending_secrets.is_empty()
            || !self.native_live.is_empty()
            || self.force_stopping.is_some()
            || self.scheduled_limit.is_some()
    }
}

impl Inner {
    /// Applies one event to the running turn's request window. Returns whether
    /// the retry the summary shows changed, so the caller publishes it.
    pub(super) fn observe_request_window(
        &self,
        record: &mut ThreadRecord,
        event: &HarnessEvent,
    ) -> bool {
        let now = self.monotonic();
        record
            .active
            .as_mut()
            .is_some_and(|active| active.window.observe(event, now))
    }

    /// The tick's look at `record`'s running turn. Returns the turn when its
    /// window just expired: it is marked stalled, and the caller ends it.
    pub(super) fn check_request_window(&self, record: &mut ThreadRecord) -> Option<TurnId> {
        let window = self.stall_window()?;
        let held = record.request_window_held();
        let now = self.monotonic();
        let wall = self.now();
        let interval = self.options.tick_interval;
        let harness = record.meta.harness;
        let active = record.active.as_mut()?;
        if !active.window.expired(now, wall, window, interval, held) {
            return None;
        }
        let message = active.window.failure(harness, window);
        tracing::warn!(
            thread_id = %record.meta.thread_id,
            turn_id = %active.turn_id,
            retrying = active.window.retry.is_some(),
            "the provider went silent; ending the turn"
        );
        active.stalled = Some(message);
        Some(active.turn_id.clone())
    }

    /// Ends a turn whose request window expired, on its own task.
    ///
    /// The force stop is scoped to `turn_id`: under the lock that starts it,
    /// it checks that the stalled turn is still the running one, so a turn
    /// that replaced it in the meantime (its real end landed and a queued
    /// message was claimed) is never stopped for it. The stop interrupts the
    /// turn and, when the agent ignores that, ends its processes; either way
    /// the settlement reads the stall.
    ///
    /// When it could not end anything (no process rein may signal), the turn
    /// is settled here, so the thread still stops waiting on it, and the
    /// session is let go the way an idle one is, through its adapter's own
    /// shutdown and never by signalling a process rein could not verify: the
    /// next turn then starts on a fresh session instead of going to the agent
    /// that stopped answering.
    pub(super) fn end_stalled_turn(self: &Arc<Self>, thread_id: ThreadId, turn_id: TurnId) {
        let manager = ThreadManager {
            inner: Arc::clone(self),
        };
        tokio::spawn(async move {
            let target = format!("{STALL_TARGET}{turn_id}");
            let refused = match manager.force_stop_agent(&thread_id, Some(&target)).await {
                Ok(()) => false,
                Err(error) => {
                    tracing::warn!(%thread_id, %error, "a stalled turn's agent could not be stopped");
                    true
                }
            };
            let Ok(handle) = manager.inner.handle(&thread_id).await else {
                return;
            };
            let (message, retired, owed) = {
                let mut record = handle.lock().await;
                let message = match record.active.as_ref() {
                    Some(active) if active.turn_id == turn_id => active.stalled.clone(),
                    _ => None,
                };
                let mut retired = None;
                let mut owed = None;
                if refused
                    && message.is_some()
                    && let Some(generation) = record.live_generation()
                {
                    owed = record
                        .owe_history_after_retiring()
                        .then(|| record.meta.clone());
                    retired = record.retire_idle_session(generation);
                }
                (message, retired, owed)
            };
            if let Some(meta) = owed {
                manager.inner.save_history_handoff(&meta).await;
            }
            if let Some((session, done)) = retired {
                tracing::warn!(%thread_id, "letting go of a stalled session rein could not stop");
                manager
                    .inner
                    .retire_in_background(thread_id.clone(), session, done);
            }
            if let Some(message) = message {
                manager
                    .inner
                    .settle_turn(&handle, &turn_id, TurnEnd::failed(message, None, false))
                    .await;
            }
        });
    }
}

/// The prefix of the force-stop target that names a stalled turn.
const STALL_TARGET: &str = "stall:";

/// The turn a force-stop target names as stalled, when it names one.
pub(super) fn stalled_turn_of(agent_id: &str) -> Option<&str> {
    agent_id.strip_prefix(STALL_TARGET)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retry(delay_ms: Option<u64>) -> HarnessEvent {
        HarnessEvent::ProviderRetry {
            message: "Codex is retrying a failed request: Reconnecting... 2/5".into(),
            attempt: Some(2),
            max_attempts: Some(5),
            delay_ms,
        }
    }

    const WINDOW: Duration = Duration::from_secs(15 * 60);
    const TICK: Duration = Duration::from_millis(250);

    /// Walks the window tick by tick from `from` for `span`, as the manager
    /// would, and returns whether it expired on the last tick.
    fn walk(
        window: &mut RequestWindow,
        from: (Instant, DateTime<Utc>),
        span: Duration,
        held: bool,
    ) -> bool {
        let step = Duration::from_secs(5);
        let mut elapsed = Duration::ZERO;
        let mut expired = false;
        while elapsed < span {
            elapsed = (elapsed + step).min(span);
            let wall = from.1 + chrono::Duration::from_std(elapsed).unwrap();
            // A five-second tick interval keeps the walk short.
            expired = window.expired(from.0 + elapsed, wall, WINDOW, step, held);
            assert!(!expired || elapsed == span, "expired early, at {elapsed:?}");
        }
        expired
    }

    #[test]
    fn silence_for_the_whole_window_expires_it_once_armed() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        // The first look only arms it.
        assert!(!window.expired(start.0, start.1, WINDOW, TICK, false));
        assert!(!walk(
            &mut window,
            start,
            WINDOW - Duration::from_secs(5),
            false
        ));
        assert!(walk(&mut window, start, WINDOW, false));
    }

    #[test]
    fn life_restarts_the_window_and_ends_the_retry() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        window.expired(start.0, start.1, WINDOW, TICK, false);
        assert!(window.observe(&retry(Some(60_000)), start.0));
        assert!(window.retry_view().is_some());
        let later = start.0 + Duration::from_secs(600);
        assert!(window.observe(&HarnessEvent::Progress, later));
        assert_eq!(window.retry_view(), None);
        // Fifteen minutes from the progress, not from the retry, and the
        // retry's delay no longer counts.
        assert!(!window.expired(
            start.0 + Duration::from_secs(1000),
            start.1,
            WINDOW,
            Duration::from_secs(3600),
            false
        ));
        assert!(window.expired(
            later + WINDOW,
            start.1,
            WINDOW,
            Duration::from_secs(3600),
            false
        ));
    }

    #[test]
    fn a_retry_s_delay_extends_the_window() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        window.expired(start.0, start.1, WINDOW, TICK, false);
        window.observe(&retry(Some(120_000)), start.0);
        let long = Duration::from_secs(3600);
        assert!(!window.expired(start.0 + WINDOW, start.1, WINDOW, long, false));
        assert!(window.expired(
            start.0 + WINDOW + Duration::from_secs(120),
            start.1,
            WINDOW,
            long,
            false
        ));
    }

    #[test]
    fn a_steer_or_background_report_is_not_life() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        window.expired(start.0, start.1, WINDOW, TICK, false);
        let later = start.0 + Duration::from_secs(600);
        window.observe(
            &HarnessEvent::SteerReceipt {
                steer_id: "s".into(),
                accepted: true,
            },
            later,
        );
        window.observe(
            &HarnessEvent::BackgroundWork {
                tasks: Vec::new(),
                wakeup_at: None,
                crons: Vec::new(),
            },
            later,
        );
        assert!(window.expired(
            start.0 + WINDOW,
            start.1,
            WINDOW,
            Duration::from_secs(3600),
            false
        ));
    }

    #[test]
    fn held_silence_never_expires_and_restarts_the_window() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        window.expired(start.0, start.1, WINDOW, TICK, false);
        // A tool runs for an hour.
        assert!(!walk(&mut window, start, Duration::from_secs(3600), true));
        // Then the window counts from the end of the hold.
        let after = (
            start.0 + Duration::from_secs(3600),
            start.1 + chrono::Duration::seconds(3600),
        );
        assert!(!walk(
            &mut window,
            after,
            WINDOW - Duration::from_secs(5),
            false
        ));
        assert!(walk(&mut window, after, WINDOW, false));
    }

    #[test]
    fn a_tick_that_overran_its_interval_is_host_sleep_not_silence() {
        for (mono, wall) in [
            // Windows: the monotonic clock runs on through sleep.
            (WINDOW * 2, chrono::Duration::zero()),
            // Linux and macOS: only the wall clock moves.
            (Duration::ZERO, chrono::Duration::seconds(3600)),
        ] {
            let mut window = RequestWindow::default();
            let start = (Instant::now(), Utc::now());
            window.expired(start.0, start.1, WINDOW, TICK, false);
            assert!(
                !window.expired(start.0 + mono, start.1 + wall, WINDOW, TICK, false),
                "a sleep is not silence"
            );
            // The window restarted when the host woke.
            let woke = start.0 + mono;
            assert!(!window.expired(
                woke + Duration::from_millis(250),
                start.1 + wall,
                WINDOW,
                TICK,
                false
            ));
        }
    }

    /// A retry ends a reasoning hold, so a retried request that then goes
    /// silent still fails the turn after the window and the retry's delay.
    #[test]
    fn a_retry_ends_the_reasoning_hold_and_silence_then_expires() {
        let mut window = RequestWindow::default();
        let start = (Instant::now(), Utc::now());
        window.expired(start.0, start.1, WINDOW, TICK, false);
        window.observe(&HarnessEvent::Reasoning { open: true }, start.0);
        // A long think is held, however long it runs.
        let held = window.reasoning();
        assert!(held);
        assert!(!walk(&mut window, start, Duration::from_secs(3600), held));
        let retried = (
            start.0 + Duration::from_secs(3600),
            start.1 + chrono::Duration::seconds(3600),
        );
        window.observe(&retry(Some(5_000)), retried.0);
        let held = window.reasoning();
        assert!(!held, "a retry ends the hold");
        assert!(!walk(&mut window, retried, WINDOW, held));
        assert!(walk(
            &mut window,
            retried,
            WINDOW + Duration::from_secs(5),
            held
        ));
        assert!(
            window
                .failure(HarnessKind::Codex, WINDOW)
                .starts_with("Codex is retrying")
        );
    }

    #[test]
    fn the_failure_names_the_retry_or_the_provider() {
        let mut window = RequestWindow::default();
        let silent = window.failure(HarnessKind::ClaudeCode, WINDOW);
        assert_eq!(
            silent,
            "Claude Code sent nothing for 15 minutes, so rein stopped the turn. The provider or a gateway may not be responding. Send the message again to retry."
        );
        window.observe(&retry(None), Instant::now());
        assert_eq!(
            window.failure(HarnessKind::Codex, WINDOW),
            "Codex is retrying a failed request: Reconnecting... 2/5. Then nothing came back for 15 minutes, so rein stopped the turn. Send the message again to retry."
        );
    }
}
