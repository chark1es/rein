//! Keeps a session in the permission level rein gave it.
//!
//! An agent can change its own level: it leaves plan mode, or a setting on its
//! side changes. The thread's level is the person's choice, so rein puts the
//! agent back instead of following it:
//!
//! - A level that allows more is put back as soon as the agent announces it,
//!   during a turn and between turns. When that fails, the turn is stopped.
//! - Any other change is put back before the next prompt, which is not sent
//!   when that fails.
//! - A mode change the person approved, such as leaving plan mode, stands for
//!   the turn the agent asked in, up to the level they approved. It does not
//!   cover a change the agent announced before the approval, nor one a
//!   subagent's session asked for.
//! - An agent that listed no modes has nothing rein can set. One that then
//!   announces a wider level is stopped, unless it lists its modes by then.
//!
//! What counts is the newest thing the agent said, in the order it wrote its
//! frames. An announcement older than the answer to rein's own switch, or one
//! that names the level rein asked for, changes nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_protocol::RuntimeMode;
use tokio::sync::mpsc;

use super::{AcpSessionPolicy, AcpShared, cancel_pending_permissions, lock, vendor_events};
use crate::HarnessEvent;
use crate::acp::permissions::{AcpPermissions, label};
use crate::acp::protocol::{mode_option, parse_config_modes, string_field};
use crate::acp::{AcpClient, AcpConfigSnapshot, AcpError, AcpMode, AcpSessionInfo};
use crate::stop_gate::StopGate;

/// How long the agent may take to go back to the thread's level.
const RESTORE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often rein puts the level back before a new prompt starts the count
/// again. An agent that keeps changing it is not going to stay.
const RESTORE_LIMIT: u32 = 3;
/// How long a switch that was refused, or answered with another level, waits
/// for an announcement still on its way that says the agent has it already.
const ECHO_GRACE: Duration = Duration::from_millis(250);
/// How long a turn stopped for its level may take to end.
const STOP_BOUND: Duration = Duration::from_secs(10);
const STOP_POLL: Duration = Duration::from_millis(50);
/// How much of the agent's own mode id a message quotes.
const MODE_ID_CHARS: usize = 48;

/// What a Stop needs, whether the person asked for it or the guard did.
#[derive(Clone)]
pub(super) struct TurnStopper {
    pub(super) client: AcpClient,
    pub(super) session_id: String,
    pub(super) prompt_running: Arc<AtomicBool>,
    pub(super) interrupt_requested: Arc<AtomicBool>,
    pub(super) stop_gate: Arc<StopGate>,
    pub(super) shared: Arc<Mutex<AcpShared>>,
    pub(super) events: mpsc::WeakSender<HarnessEvent>,
}

impl TurnStopper {
    pub(super) async fn stop(&self) -> Result<(), AcpError> {
        // A prompt still being prepared is not written after this, so
        // there is nothing at the agent to cancel.
        if !self.prompt_running.load(Ordering::SeqCst)
            || !self.stop_gate.stop(&self.interrupt_requested)
        {
            return Ok(());
        }
        // An agent blocked on a permission answer may never reach its cancel
        // point: the ACP spec has the client answer every open request
        // `cancelled` when it cancels. They are only queued: `session/cancel`
        // takes the same writer, so it cannot overtake them.
        cancel_pending_permissions(&self.client, &self.shared, &self.events, false).await;
        if !vendor_events::prompt_started(&self.client, &self.shared, &self.prompt_running).await {
            // The prompt ended while Stop waited to cancel it.
            return Ok(());
        }
        self.client.cancel(&self.session_id).await
    }
}

/// Writes a mode where the agent takes it, and returns the sequence number of
/// the frame that confirmed it with the option list the answer carried.
pub(super) async fn write_mode(
    client: &AcpClient,
    session_id: &str,
    permissions: AcpPermissions,
    config_id: Option<&str>,
    mode_id: &str,
) -> Result<(u64, Option<AcpConfigSnapshot>), AcpError> {
    match config_id {
        Some(config_id) => {
            let reply = client
                .set_config_option_sequenced(session_id, config_id, mode_id)
                .await?;
            // An otherwise successful reply that explicitly reports a
            // different level cannot confirm our write or a guard restore.
            let Some(actual) = reply
                .1
                .as_ref()
                .and_then(|list| crate::acp::vendor::option(&list.config, config_id))
                .and_then(|option| string_field(option, &["currentValue", "current_value"]))
                .filter(|actual| !permissions.same_level(actual, mode_id))
            else {
                return Ok(reply);
            };
            // Some agents answer with the list from before the write and
            // announce the new one a moment later. Only a frame after the
            // answer counts, and only while it is the newest.
            let deadline = tokio::time::Instant::now() + ECHO_GRACE;
            loop {
                let confirmed = client
                    .announced_mode(session_id, Some(config_id), permissions.announced_as_mode())
                    .filter(|(seq, id)| *seq > reply.0 && permissions.same_level(id, mode_id));
                if let Some((seq, _)) = confirmed {
                    return Ok((seq, reply.1));
                }
                if client.is_closed() || tokio::time::Instant::now() >= deadline {
                    return Err(AcpError::Protocol {
                        message: format!(
                            "the agent reported permission level `{}` after being asked for `{}`",
                            short_id(&actual),
                            short_id(mode_id)
                        ),
                    });
                }
                tokio::time::sleep(STOP_POLL).await;
            }
        }
        None => client
            .set_mode_sequenced(session_id, mode_id)
            .await
            .map(|seq| (seq, None)),
    }
}

/// The level the session has to run in.
#[derive(Clone, Debug)]
pub(super) struct HeldMode {
    pub(super) mode: RuntimeMode,
    /// The agent's id for it. `None` when the agent named no modes: rein never
    /// set one then, and has no way to until the agent lists them.
    pub(super) id: Option<String>,
    /// The mode the opening reply said the session runs in. Without a list of
    /// modes it is all rein knows, and hearing it again is no change.
    pub(super) opened_in: Option<String>,
    /// The option that selects it, for an agent that has one.
    pub(super) config_id: Option<String>,
    /// The frame that confirmed it. Only what the agent said later counts.
    pub(super) since: u64,
}

/// One mode change the person approved.
#[derive(Clone)]
pub(super) struct Approval {
    /// The prompt the agent asked in.
    generation: u64,
    /// The last frame read before the approval. The switch comes after it.
    after: u64,
    /// The most the approval allows. Some agents use an opaque option id, so
    /// the first recognized change can supply a level short of Full access.
    mode: Option<RuntimeMode>,
}

struct State {
    held: HeldMode,
    approved: Option<Approval>,
    restores: u32,
    /// Why the guard stopped the running turn.
    stopped: Option<String>,
    /// A new prompt is being prepared and [`ModeGuard::before_prompt`] has not
    /// passed it yet. What is wrong with the level until then is for that check
    /// to settle, not a reason to stop the new prompt.
    preparing: bool,
}

/// The agent's own level, when it is not the held one.
struct Drift {
    id: String,
    /// The frame that announced it.
    seq: u64,
    /// Whether it may allow what the held level does not.
    wider: bool,
}

pub(super) struct ModeGuard {
    turn: TurnStopper,
    policy: AcpSessionPolicy,
    state: Mutex<State>,
    /// Held while a level is written, so an announcement that belongs to one
    /// switch is not judged against the level before it.
    switch: tokio::sync::Mutex<()>,
    checking: AtomicBool,
}

impl ModeGuard {
    pub(super) fn new(turn: TurnStopper, policy: AcpSessionPolicy, held: HeldMode) -> Self {
        Self {
            turn,
            policy,
            state: Mutex::new(State {
                held,
                approved: None,
                restores: 0,
                stopped: None,
                preparing: false,
            }),
            switch: tokio::sync::Mutex::new(()),
            checking: AtomicBool::new(false),
        }
    }

    /// The session this guard keeps in its level.
    pub(super) fn session_id(&self) -> &str {
        &self.turn.session_id
    }

    pub(super) fn stopper(&self) -> TurnStopper {
        self.turn.clone()
    }

    /// Keeps the guard still while rein switches the level itself.
    pub(super) async fn switching(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.switch.lock().await
    }

    /// The level the session has to run in.
    pub(super) fn held_mode(&self) -> RuntimeMode {
        lock(&self.state).held.mode
    }

    /// Rein switched the session to `held`.
    pub(super) fn hold(&self, held: HeldMode) {
        let mut state = lock(&self.state);
        state.held = held;
        state.approved = None;
        state.restores = 0;
    }

    /// A new prompt took the turn's slot; [`Self::before_prompt`] follows.
    pub(super) fn prepare(&self) {
        lock(&self.state).preparing = true;
    }

    /// The person approved a mode change the agent asked for in the prompt
    /// `generation`. `chosen` says that they picked this option themselves,
    /// rather than rein picking it for a plain Approve.
    ///
    /// Returns the approval it replaces, for [`Self::undo_approval`]. `None`
    /// when it changed nothing.
    pub(super) fn approve_for_turn(
        &self,
        generation: u64,
        option: &str,
        chosen: bool,
    ) -> Option<Option<Approval>> {
        let permissions = self.policy.permissions;
        // This agent's modes are not its permission level, so leaving one says
        // nothing about the level, whatever the option is called. A request
        // left over from an earlier prompt says nothing about this one.
        if !permissions.announced_as_mode() || generation != self.turn.client.prompt_generation() {
            return None;
        }
        // A plain Approve never showed the person that it means Full access.
        let named = permissions
            .runtime_mode(option)
            .filter(|mode| chosen || *mode != RuntimeMode::FullAccess);
        let mut state = lock(&self.state);
        // A generic "yes" can only mean leaving Plan. From another level it
        // does not say how much more the agent asked for.
        if named.is_none() && state.held.mode != RuntimeMode::Plan {
            return None;
        }
        // Cursor CLI has exactly one known way out of Plan. For a provider
        // with several choices, a generic "yes" cannot select Full access.
        let mode = named.or(match permissions {
            AcpPermissions::Modes(
                [(_, RuntimeMode::Plan), (_, exit)] | [(_, exit), (_, RuntimeMode::Plan)],
            ) => Some(*exit),
            _ => None,
        });
        // The agent may be in this mode already and announce nothing more.
        if mode.is_some()
            && state
                .approved
                .as_ref()
                .is_some_and(|known| known.generation == generation && known.mode == mode)
        {
            return None;
        }
        Some(state.approved.replace(Approval {
            generation,
            after: self.turn.client.last_frame_seq(),
            mode,
        }))
    }

    /// The answer that carried an approval never reached the agent, so a
    /// change it makes now is not the one the person approved.
    pub(super) fn undo_approval(self: &Arc<Self>, previous: Option<Approval>) {
        lock(&self.state).approved = previous;
        self.check();
    }

    /// Why the guard stopped the turn that just ended, if it did.
    pub(super) fn take_stopped(&self) -> Option<String> {
        lock(&self.state).stopped.take()
    }

    /// Puts the level back before a prompt. The error says why the prompt must
    /// not be sent. The process is ended when it may allow too much, or when
    /// only a new one can have the level, so the next message starts one in it.
    pub(super) async fn before_prompt(&self, info: &mut AcpSessionInfo) -> Result<(), String> {
        let _switch = self.switch.lock().await;
        {
            let mut state = lock(&self.state);
            state.stopped = None;
            state.restores = 0;
            // The generation still names the last prompt until this one is
            // written, so its approval would cover a change made meanwhile.
            state.approved = None;
            if info.mode_config_id.is_some() {
                state.held.config_id = info.mode_config_id.clone();
                // The option can name the level differently from the modes the
                // session opened with, or be the first to name it at all.
                state.held.id = self.id_among(&state.held, &info.modes);
            }
        }
        // An option list can also come with the answer to another switch.
        let listed = info
            .mode_config_id
            .is_some()
            .then(|| info.current_mode_id.clone())
            .flatten()
            .map(|id| (info.config_seq, id));
        let Some(drift) = self.drift(listed) else {
            lock(&self.state).preparing = false;
            return Ok(());
        };
        if let Err(error) = self.restore().await {
            if drift.wider || self.policy.permissions.fixed_at_start() {
                self.turn.client.kill();
            }
            return Err(self.failure(&drift, &error, "The message was not sent."));
        }
        let mut state = lock(&self.state);
        state.preparing = false;
        info.current_mode_id = state.held.id.clone();
        Ok(())
    }

    /// Looks at the agent's newest level, and puts a wider one back in the
    /// background. Called for each announcement and when a turn ends.
    pub(super) fn check(self: &Arc<Self>) {
        if self.exceeded().is_none() || self.checking.swap(true, Ordering::SeqCst) {
            return;
        }
        let guard = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let generation = guard.turn.client.prompt_generation();
                let settled = guard.put_back().await;
                guard.checking.store(false, Ordering::SeqCst);
                // An announcement that came just before the flag was cleared
                // started no check of its own. Neither did one in a prompt
                // that began while the one before it was being stopped.
                if (!settled && guard.turn.client.prompt_generation() == generation)
                    || guard.turn.client.is_closed()
                    || guard.exceeded().is_none()
                    || guard.checking.swap(true, Ordering::SeqCst)
                {
                    return;
                }
            }
        });
    }

    /// Returns `false` when the agent stays in the wider level.
    async fn put_back(&self) -> bool {
        let error = {
            let _switch = self.switch.lock().await;
            if self.turn.client.is_closed() {
                return true;
            }
            let Some(drift) = self.exceeded() else {
                return true;
            };
            tracing::warn!(
                target: "rein_harness::acp",
                harness = ?self.policy.harness,
                mode = %short_id(&drift.id),
                "the agent changed its own permission level; putting the thread's back"
            );
            match self.restore().await {
                Ok(()) => return true,
                Err(error) => error,
            }
        };
        tokio::time::sleep(ECHO_GRACE).await;
        let drift = {
            // The person may be switching the level, or the next prompt
            // putting it back: that decides first.
            let _switch = self.switch.lock().await;
            if self.turn.client.is_closed() {
                return true;
            }
            let Some(drift) = self.exceeded() else {
                return true;
            };
            drift
        };
        self.stop_turn(&drift, &error).await;
        false
    }

    /// Ends the running turn, and the process when the turn does not end.
    /// Between turns nothing runs, and [`Self::before_prompt`] decides. That
    /// includes a next prompt still being prepared, which holds the turn's slot
    /// under the last prompt's generation.
    async fn stop_turn(&self, drift: &Drift, error: &str) {
        let running = || {
            self.turn.prompt_running.load(Ordering::SeqCst) && !lock(&self.state).preparing
        };
        let generation = self.turn.client.prompt_generation();
        let message = self.failure(drift, error, "rein stopped the turn.");
        if !running() {
            return;
        }
        lock(&self.state).stopped = Some(message);
        let cancelled = self.turn.stop().await.is_ok();
        let deadline = tokio::time::Instant::now() + STOP_BOUND;
        while cancelled && running() && self.turn.client.prompt_generation() == generation {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(STOP_POLL).await;
        }
        if running() && self.turn.client.prompt_generation() == generation {
            self.turn.client.kill();
        }
    }

    /// Asks the agent for the held level again.
    async fn restore(&self) -> Result<(), String> {
        {
            let mut state = lock(&self.state);
            state.restores += 1;
            if state.restores > RESTORE_LIMIT {
                return Err("it changed it again each time".into());
            }
        }
        if self.policy.permissions.fixed_at_start() {
            return Err("its level is set when it starts".into());
        }
        let held = self.held();
        let Some(id) = held.id else {
            return Err("it offers no way to choose one".into());
        };
        let written = write_mode(
            &self.turn.client,
            &self.turn.session_id,
            self.policy.permissions,
            held.config_id.as_deref(),
            &id,
        );
        match tokio::time::timeout(RESTORE_TIMEOUT, written).await {
            Ok(Ok((seq, _))) => {
                let mut state = lock(&self.state);
                state.held.since = state.held.since.max(seq);
                Ok(())
            }
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("it did not answer".into()),
        }
    }

    /// A level that allows more than the held one and that nobody approved.
    fn exceeded(&self) -> Option<Drift> {
        let drift = self.drift(None)?;
        let mut state = lock(&self.state);
        if self.turn.prompt_running.load(Ordering::SeqCst)
            && let Some(approval) = state.approved.as_mut()
            && approval.generation == self.turn.client.prompt_generation()
            && drift.seq > approval.after
            && let Some(mode) = self.policy.permissions.runtime_mode(&drift.id)
            && (mode != RuntimeMode::FullAccess || approval.mode.is_some())
            && mode.clamped_to(*approval.mode.get_or_insert(mode)) == mode
        {
            return None;
        }
        drift.wider.then_some(drift)
    }

    /// The held level, with the option that names the agent's mode when the
    /// session opened without one: an agent can list it later, and one whose
    /// level is fixed at its start only reports it there.
    fn held(&self) -> HeldMode {
        let mut held = lock(&self.state).held.clone();
        let permissions = self.policy.permissions;
        // Modes the session opened with win where this adapter reads them
        // first, so the option is not where that agent's level is.
        if held.config_id.is_some()
            || !permissions.announced_as_mode()
            || (!self.policy.config_options_first && held.id.is_some())
        {
            return held;
        }
        let list = self.turn.client.latest_config_update(&self.turn.session_id);
        let Some(option) = list.as_ref().and_then(|list| mode_option(&list.config)) else {
            return held;
        };
        if !permissions.fixed_at_start() {
            let modes = parse_config_modes(option);
            if modes.is_empty() {
                return held;
            }
            held.id = self.id_among(&held, &modes);
        }
        held.config_id = string_field(option, &["id"]);
        held
    }

    /// The id for the held level in a list of `modes`: the one rein set when
    /// it is there, or the list's own name for the level.
    fn id_among(&self, held: &HeldMode, modes: &[AcpMode]) -> Option<String> {
        held.id
            .clone()
            .filter(|id| modes.iter().any(|mode| mode.id == *id))
            .or_else(|| self.policy.permissions.mode_id(held.mode, modes))
            .or_else(|| held.id.clone())
    }

    /// Compares the newest level the agent named with the held one. `listed`
    /// is one the caller read from an option list itself.
    fn drift(&self, listed: Option<(u64, String)>) -> Option<Drift> {
        let held = self.held();
        let permissions = self.policy.permissions;
        let (seq, id) = self
            .turn
            .client
            .announced_mode(
                &self.turn.session_id,
                held.config_id.as_deref(),
                permissions.announced_as_mode(),
            )
            .into_iter()
            .chain(listed)
            .filter(|(seq, _)| *seq > held.since)
            .max_by_key(|(seq, _)| *seq)?;
        let known = held.id.as_ref().or(held.opened_in.as_ref());
        if known == Some(&id) || permissions.runtime_mode(&id) == Some(held.mode) {
            return None;
        }
        let wider = permissions.exceeds(&id, held.mode);
        // An agent that listed no modes cannot be put back, so a stricter one
        // is left as it is rather than refusing every message.
        (wider || held.id.is_some()).then_some(Drift { id, seq, wider })
    }

    fn failure(&self, drift: &Drift, error: &str, outcome: &str) -> String {
        format!(
            "{} changed its own permission level to `{}` and could not be set back to {} ({error}). {outcome}",
            self.policy.failure_label,
            short_id(&drift.id),
            label(lock(&self.state).held.mode),
        )
    }
}

fn short_id(id: &str) -> String {
    id.chars()
        .filter(|c| !c.is_control())
        .take(MODE_ID_CHARS)
        .collect()
}
