//! Thread lifecycle: the stored-settlement model of ADR-056.
//!
//! Settlement, pins and list order are stored facts in the thread's event log,
//! the way T3 Code stores them: a thread is Settled because a `settled` event
//! says so, not because a clock says so at read time. What *is* derived is the
//! live part: whether the thread is working (with a 2-second exit grace),
//! whether its snooze is in effect, whether it is unread, and which section of
//! the list it belongs in. The functions here are pure so the daemon decides
//! once and every client renders the same answer (ADR-001), and so clock-skew
//! behaviour is testable.
//!
//! The pre-ADR-056 predicate lives in [`legacy`], used only by the one-time
//! journal migration.

use chrono::{DateTime, Duration, Utc};
use rein_protocol::{
    AgentState, HarnessKind, SettledOverride, ThreadLifecycleSettings, ThreadSection, ThreadTab,
    TurnStatus,
};
use serde::{Deserialize, Serialize};

pub mod legacy;

/// A thread that stopped working stays Working for this long (T3 Code's
/// `WORKING_EXIT_GRACE_MS`), so a continuation that starts moments later does
/// not flap the row.
pub const DEFAULT_WORKING_EXIT_GRACE: Duration = Duration::seconds(2);
/// A run that completed this long ago gets no exit grace (T3's
/// `STALE_EXIT_MS`).
pub const DEFAULT_STALE_BYPASS: Duration = Duration::seconds(60);
/// A user message this recent with no run after it counts as a queued turn
/// start (T3's `QUEUED_TURN_START_GRACE_MS`).
pub const QUEUED_TURN_START_GRACE: Duration = Duration::minutes(2);
/// The longest order key the daemon stores.
pub const MAX_ORDER_KEY_LEN: usize = 64;

/// Timings shared by the daemon and its tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleSettings {
    /// Time a thread that stopped working remains in Working (default 2 s).
    pub working_exit_grace: Duration,
    /// Age of a run completion after which the grace is skipped (default 60 s).
    pub stale_working_bypass: Duration,
}

impl Default for LifecycleSettings {
    fn default() -> Self {
        Self {
            working_exit_grace: DEFAULT_WORKING_EXIT_GRACE,
            stale_working_bypass: DEFAULT_STALE_BYPASS,
        }
    }
}

impl LifecycleSettings {
    /// Settings with a different exit grace.
    pub fn with_working_exit_grace(mut self, grace: Duration) -> Self {
        self.working_exit_grace = grace;
        self
    }

    /// Settings with a different stale bypass.
    pub fn with_stale_bypass(mut self, bypass: Duration) -> Self {
        self.stale_working_bypass = bypass;
        self
    }
}

/// Identifies this version of the fold ([`ThreadState::apply`]) by this file's
/// own text (ADR-263).
///
/// A stored [`ThreadState`] is only a shortcut past the events it was folded
/// from, so one another version of these rules folded must not be used. Any
/// edit here changes the value, a comment's included: that costs one full
/// replay, while a version number someone forgot to raise would keep a wrong
/// state for good.
pub const FOLD_VERSION: u64 = text_fingerprint(include_str!("lifecycle.rs"));

/// FNV-1a over `text`, at compile time.
const fn text_fingerprint(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut index = 0;
    while index < bytes.len() {
        hash = (hash ^ bytes[index] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        index += 1;
    }
    hash
}

/// The observable phase of a thread's runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// No turn is active.
    Idle,
    /// A turn is waiting to start.
    Queued,
    /// A turn is streaming or executing tools.
    Running,
    /// The harness raised an approval or question hand.
    AwaitingApproval,
    /// The last turn completed (successfully or not).
    Completed {
        /// How it ended.
        status: TurnStatus,
    },
    /// The provider reported a usage limit.
    RateLimited,
}

impl Phase {
    /// Whether a turn is running, queued or blocked on the user.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::AwaitingApproval)
    }
}

/// Usage-limit state, including whether auto-resume is armed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimit {
    /// When the provider resets, if known.
    pub reset_at: Option<DateTime<Utc>>,
    /// Whether the daemon will resume automatically.
    pub auto_resume: bool,
}

/// Everything the lifecycle needs to know about one thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadState {
    /// Current phase.
    pub phase: Phase,
    /// Agent state for the orb/static-glyph mapping.
    pub agent_state: AgentState,
    /// When the thread was created.
    pub created_at: DateTime<Utc>,
    /// The stored settlement decision; `None` follows the automatic rules.
    pub settled_override: Option<SettledOverride>,
    /// When the thread settled.
    pub settled_at: Option<DateTime<Utc>>,
    /// When the thread last came back from Settled.
    pub unsettled_at: Option<DateTime<Utc>>,
    /// When the thread was archived; only [`ThreadEvent::Archived`] sets it.
    ///
    /// An archived thread is always settled too, so everything that leaves a
    /// settled thread alone leaves it alone. Whatever takes it out of Settled
    /// (a message, a pin) takes it out of the archive, and so does a raised
    /// hand.
    pub archived_at: Option<DateTime<Utc>>,
    /// Whether the archived thread was already settled, so restoring it puts
    /// it back in Settled rather than Active.
    pub archived_from_settled: bool,
    /// When the thread was pinned.
    pub pinned_at: Option<DateTime<Utc>>,
    /// Order inside Pinned.
    pub pin_order_key: Option<String>,
    /// Order inside Active.
    pub active_order_key: Option<String>,
    /// A pin replayed from a pre-ADR-056 `ManualMove`: it keeps its old
    /// meaning and ends at the next turn, unless the migration made it
    /// durable.
    pub legacy_pin: bool,
    /// Stored snooze expiry; kept while a raised hand shows the thread early.
    pub snoozed_until: Option<DateTime<Utc>>,
    /// When the current snooze was set.
    pub snoozed_at: Option<DateTime<Utc>>,
    /// When a snooze last ended early (by the person, a message or an answer).
    pub last_snooze_wake_at: Option<DateTime<Utc>>,
    /// Set while this thread's auto-settle is Never.
    pub auto_settle_disabled_at: Option<DateTime<Utc>>,
    /// When the person last opened the thread.
    pub last_visited_at: Option<DateTime<Utc>>,
    /// Last message sent into the thread as the user role, typed or automatic.
    pub last_user_message_at: Option<DateTime<Utc>>,
    /// Last message the person typed.
    pub last_user_authored_at: Option<DateTime<Utc>>,
    /// When the last turn was requested.
    pub last_turn_requested_at: Option<DateTime<Utc>>,
    /// When the last turn started.
    pub last_turn_started_at: Option<DateTime<Utc>>,
    /// When the last turn completed.
    pub last_turn_completed_at: Option<DateTime<Utc>>,
    /// When the thread last stopped working; set inside [`Self::apply`] so a
    /// replay gives the same value.
    pub returned_at: Option<DateTime<Utc>>,
    /// When the thread's placement (pin, settlement, snooze, order) last
    /// changed, by anyone. A change during the exit grace ends the grace.
    pub placement_changed_at: Option<DateTime<Utc>>,
    /// When the person last placed the thread by hand.
    pub user_placed_at: Option<DateTime<Utc>>,
    /// Newest activity (messages, turns, hands); placement changes and
    /// visits never move it.
    pub last_activity: DateTime<Utc>,
    /// Last event observed for this thread, of any kind.
    pub last_event_at: DateTime<Utc>,
    /// Last turn outcome.
    pub last_turn_status: Option<TurnStatus>,
    /// An approval is waiting.
    pub pending_approval: bool,
    /// A question is waiting.
    pub pending_question: bool,
    /// When the waiting question was asked.
    pub question_asked_at: Option<DateTime<Utc>>,
    /// A failure is waiting to be seen.
    pub pending_failure: bool,
    /// When the newest failure happened.
    pub failure_at: Option<DateTime<Utc>>,
    /// Guest messages waiting for the owner to send or dismiss (ADR-044).
    pub pending_guest_requests: u32,
    /// Ids of the requests counted above.
    ///
    /// A removal names its request, so replaying the same resolved event (a
    /// sweep after a crash between the claim and its event) can never lower
    /// the count for a different waiting message.
    pub guest_requests: std::collections::BTreeSet<String>,
    /// The host disappeared while work was active.
    pub host_unreachable: bool,
    /// When the host was lost.
    pub host_lost_at: Option<DateTime<Utc>>,
    /// Usage-limit state.
    pub usage_limit: Option<UsageLimit>,
    /// Number of turns started in this thread.
    pub turn_count: u32,
    /// Background work the thread waits on outlives its run: a watched pull
    /// request or a subagent child that is still working (T3's
    /// `backgroundWorkHoldsCompletion`).
    ///
    /// It is live, not journaled: the daemon sets it from its watch registry
    /// and its child threads through [`Self::set_background_work`], so a
    /// replay starts with `false` until the daemon looks again.
    pub background_work: bool,
    /// The phase underneath a raised hand when no turn was running under it:
    /// the idle, finished or paused thread a subagent's approval or secret
    /// card is shown on (ADR-151). The last hand to come down returns the
    /// thread there instead of to a run that does not exist; a pause comes
    /// back as Scheduled or RateLimited from the auto-resume setting of the
    /// moment.
    pub under_hand: Option<(Phase, AgentState)>,
}

impl ThreadState {
    /// Whether progress reported as `state` would change what the thread
    /// shows: never while a hand is up, which keeps it waiting on the person.
    pub fn shows_progress(&self, state: AgentState) -> bool {
        !self.hand_up() && self.agent_state != state
    }

    /// Whether a usage pause holds the thread, shown or underneath a raised
    /// hand (ADR-151): turning its auto-resume off must reach it either way.
    pub fn usage_paused(&self) -> bool {
        matches!(self.phase, Phase::RateLimited)
            || matches!(self.under_hand, Some((Phase::RateLimited, _)))
    }

    /// Whether a hand is up: the thread waits on the person.
    fn hand_up(&self) -> bool {
        matches!(self.phase, Phase::AwaitingApproval)
            && (self.pending_approval || self.pending_question)
    }

    /// A hand goes up: the thread waits on the person. Over a phase with no
    /// turn running (idle, finished or paused), that phase is kept for when
    /// the last hand comes down.
    fn raise_hand(&mut self) {
        if matches!(
            self.phase,
            Phase::Idle | Phase::Completed { .. } | Phase::RateLimited
        ) {
            self.under_hand = Some((self.phase.clone(), self.agent_state));
        }
        self.phase = Phase::AwaitingApproval;
        self.agent_state = AgentState::AwaitingApproval;
    }

    /// A hand comes down. The last one returns a running turn to `running`,
    /// and a thread with no turn to the phase underneath it.
    fn lower_hand(&mut self, running: AgentState) {
        if !matches!(self.phase, Phase::AwaitingApproval)
            || self.pending_approval
            || self.pending_question
        {
            return;
        }
        match self.under_hand.take() {
            Some((phase, agent_state)) => {
                self.agent_state = match (&phase, &self.usage_limit) {
                    (Phase::RateLimited, Some(limit)) => Self::limit_state(limit.auto_resume),
                    _ => agent_state,
                };
                self.phase = phase;
            }
            None => {
                self.phase = Phase::Running;
                self.agent_state = running;
            }
        }
    }

    /// Sets a phase that does not end the hands that are up. While one is
    /// up the thread keeps waiting on the person and the phase goes
    /// underneath, for the last hand to return to.
    fn set_phase_under_hands(&mut self, phase: Phase, agent_state: AgentState) {
        if self.hand_up() {
            self.under_hand = match phase {
                Phase::Running => None,
                phase => Some((phase, agent_state)),
            };
        } else {
            self.under_hand = None;
            self.phase = phase;
            self.agent_state = agent_state;
        }
    }

    /// How a usage pause shows: Scheduled when rein resumes by itself.
    fn limit_state(auto_resume: bool) -> AgentState {
        if auto_resume {
            AgentState::Scheduled
        } else {
            AgentState::RateLimited
        }
    }

    /// A brand-new thread that has never run a turn.
    pub fn new(at: DateTime<Utc>) -> Self {
        Self {
            phase: Phase::Idle,
            agent_state: AgentState::Idle,
            created_at: at,
            settled_override: None,
            settled_at: None,
            unsettled_at: None,
            archived_at: None,
            archived_from_settled: false,
            pinned_at: None,
            pin_order_key: None,
            active_order_key: None,
            legacy_pin: false,
            snoozed_until: None,
            snoozed_at: None,
            last_snooze_wake_at: None,
            auto_settle_disabled_at: None,
            last_visited_at: None,
            last_user_message_at: None,
            last_user_authored_at: None,
            last_turn_requested_at: None,
            last_turn_started_at: None,
            last_turn_completed_at: None,
            returned_at: None,
            placement_changed_at: None,
            user_placed_at: None,
            last_activity: at,
            last_event_at: at,
            last_turn_status: None,
            pending_approval: false,
            pending_question: false,
            question_asked_at: None,
            pending_failure: false,
            failure_at: None,
            pending_guest_requests: 0,
            guest_requests: std::collections::BTreeSet::new(),
            host_unreachable: false,
            host_lost_at: None,
            usage_limit: None,
            turn_count: 0,
            background_work: false,
            under_hand: None,
        }
    }

    /// Records whether background work holds the thread's completion.
    ///
    /// A thread that stops working because its last watch or child ended gets
    /// `returned_at` like any other return, so the exit grace applies. Returns
    /// whether the value changed.
    pub fn set_background_work(&mut self, held: bool, at: DateTime<Utc>) -> bool {
        if self.background_work == held {
            return false;
        }
        let was_working = is_working(self);
        self.background_work = held;
        if was_working && !is_working(self) {
            self.returned_at = Some(at);
        }
        true
    }

    /// Whether the thread is pinned.
    pub fn pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    /// Whether the stored settlement says Settled.
    pub fn is_settled(&self) -> bool {
        self.settled_override == Some(SettledOverride::Settled)
    }

    /// Whether the thread is archived. A thread that is only settled is not.
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// The best agent state after a temporarily unreachable host returns.
    fn restored_agent_state(&self) -> AgentState {
        match &self.phase {
            Phase::Queued => AgentState::Queued,
            Phase::Running => AgentState::Thinking,
            Phase::AwaitingApproval => AgentState::AwaitingApproval,
            Phase::Completed { status } => match status {
                TurnStatus::Completed => AgentState::Done,
                TurnStatus::Failed
                | TurnStatus::Interrupted
                | TurnStatus::TokenLimit
                | TurnStatus::TurnLimit => AgentState::Error,
            },
            Phase::RateLimited => {
                if self
                    .usage_limit
                    .as_ref()
                    .is_some_and(|limit| limit.auto_resume)
                {
                    AgentState::Scheduled
                } else {
                    AgentState::RateLimited
                }
            }
            Phase::Idle => AgentState::Idle,
        }
    }

    /// A message or a new turn clears any stored override, as T3 does: a
    /// settled thread that gets work is Active again.
    fn clear_override(&mut self, at: DateTime<Utc>) {
        if self.is_settled() {
            self.settled_at = None;
            self.unsettled_at = Some(at);
        }
        self.settled_override = None;
    }

    fn settle(&mut self, settled_at: DateTime<Utc>) {
        self.settled_override = Some(SettledOverride::Settled);
        self.settled_at = Some(settled_at);
        self.unsettled_at = None;
        self.pinned_at = None;
        self.pin_order_key = None;
        self.legacy_pin = false;
        self.active_order_key = None;
        self.snoozed_until = None;
        self.snoozed_at = None;
    }

    fn unsettle(&mut self, unsettled_at: Option<DateTime<Utc>>) {
        self.settled_override = Some(SettledOverride::Active);
        self.settled_at = None;
        self.unsettled_at = unsettled_at;
    }

    /// T3's `thread.pin`: the pin and its order key are set only when the
    /// pin is created; moving a pinned thread is a pin reorder.
    fn pin(&mut self, order_key: Option<String>, at: DateTime<Utc>, legacy: bool) {
        // A pre-ADR-056 pin was temporary; a durable pin on top of it is the
        // pin being created, so it takes the key it names.
        let creates = self.pinned_at.is_none() || (self.legacy_pin && !legacy);
        if self.pinned_at.is_none() {
            self.pinned_at = Some(at);
            self.legacy_pin = legacy;
        } else if !legacy {
            // A durable pin of a legacy pin makes it durable; a legacy move
            // never weakens a durable pin.
            self.legacy_pin = false;
        }
        if creates && order_key.is_some() {
            self.pin_order_key = order_key;
        }
        if self.is_settled() {
            self.unsettle(Some(at));
        }
        // Pinning a snoozed thread wakes it, and the wake is stamped the way
        // any early wake is, so the inactivity clock restarts from it.
        self.unsnooze(at);
    }

    fn unpin(&mut self) {
        self.pinned_at = None;
        self.pin_order_key = None;
        self.legacy_pin = false;
    }

    fn unsnooze(&mut self, at: DateTime<Utc>) {
        if self.snoozed_until.is_some() {
            self.last_snooze_wake_at = Some(at);
        }
        self.snoozed_until = None;
        self.snoozed_at = None;
    }

    fn visit(&mut self, at: DateTime<Utc>) {
        self.last_visited_at = Some(self.last_visited_at.map_or(at, |seen| seen.max(at)));
    }

    fn archive(&mut self, at: DateTime<Utc>) {
        if self.is_archived() {
            return;
        }
        self.archived_from_settled = self.is_settled();
        if !self.archived_from_settled {
            self.settle(at);
        }
        self.archived_at = Some(at);
    }

    fn unarchive(&mut self, at: DateTime<Utc>) {
        if self.archived_at.take().is_some() && !self.archived_from_settled {
            // An explicit Active, or the sweep would settle it again at once.
            self.unsettle(Some(at));
        }
        self.archived_from_settled = false;
    }

    /// Puts the last visit just before the last finished run (T3's
    /// `markThreadUnread`). With no finished run there is nothing to unread.
    fn mark_unread(&mut self) {
        if let (Some(completed), Some(visited)) =
            (self.last_turn_completed_at, self.last_visited_at)
            && visited >= completed
        {
            self.last_visited_at = Some(completed - Duration::milliseconds(1));
        }
    }

    /// Applies one event.
    pub fn apply(mut self, event: &ThreadEvent) -> Self {
        let at = event.at();
        let was_working = is_working(&self);
        self.last_event_at = at;
        if !event.is_placement() && !event.is_visit() {
            self.last_activity = self.last_activity.max(at);
        }
        if event.is_placement() {
            self.placement_changed_at = Some(at);
            if event.is_user_placement() {
                self.user_placed_at = Some(at);
            }
        }

        match event {
            ThreadEvent::TurnQueued { at } => {
                self.under_hand = None;
                self.phase = Phase::Queued;
                self.agent_state = AgentState::Queued;
                self.pending_failure = false;
                self.last_turn_requested_at = Some(*at);
                self.clear_override(*at);
            }
            ThreadEvent::TurnStarted { at } => {
                self.under_hand = None;
                self.phase = Phase::Running;
                self.agent_state = AgentState::Thinking;
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = false;
                self.host_unreachable = false;
                self.usage_limit = None;
                self.turn_count = self.turn_count.saturating_add(1);
                // A turn that started without a queued request was requested
                // when it started.
                let requested_for_this_turn =
                    self.last_turn_requested_at.is_some_and(|requested| {
                        self.last_turn_started_at
                            .is_none_or(|previous| requested >= previous)
                    });
                if !requested_for_this_turn {
                    self.last_turn_requested_at = Some(*at);
                }
                self.last_turn_started_at = Some(*at);
                self.clear_override(*at);
                // A pin made before ADR-056 kept its old meaning: the next
                // turn ends it.
                if self.legacy_pin {
                    self.unpin();
                }
            }
            ThreadEvent::AgentStateChanged { state, .. } => {
                // Progress under a raised hand (a parent working on while a
                // subagent's card is shown) stays underneath it: the thread
                // keeps showing that it needs the person (ADR-151).
                if !self.hand_up() {
                    self.agent_state = *state;
                }
            }
            ThreadEvent::Rewound { removed_turns, .. } => {
                self.under_hand = None;
                self.turn_count = self.turn_count.saturating_sub(*removed_turns);
                self.phase = Phase::Completed {
                    status: TurnStatus::Completed,
                };
                self.agent_state = AgentState::Done;
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = false;
                self.usage_limit = None;
            }
            ThreadEvent::ApprovalRequested { at } => {
                // A subagent can still ask through an archived thread, and
                // nobody would see the card there.
                self.unarchive(*at);
                self.raise_hand();
                self.pending_approval = true;
            }
            ThreadEvent::ApprovalResolved { .. } => {
                self.pending_approval = false;
                self.lower_hand(AgentState::RunningTool);
            }
            ThreadEvent::QuestionAsked { at, first_asked_at } => {
                self.unarchive(*at);
                self.raise_hand();
                self.pending_question = true;
                self.question_asked_at = Some(first_asked_at.unwrap_or(*at));
            }
            ThreadEvent::QuestionAnswered { at, automatic } => {
                self.pending_question = false;
                self.lower_hand(AgentState::Thinking);
                // Answering is the person acting on the thread: it ends a
                // snooze, as in T3. rein closing it by itself is not.
                if !automatic {
                    self.unsnooze(*at);
                }
            }
            ThreadEvent::TurnCompleted { status, at } => {
                self.under_hand = None;
                self.phase = Phase::Completed { status: *status };
                self.agent_state = match status {
                    TurnStatus::Completed => AgentState::Done,
                    TurnStatus::Failed
                    | TurnStatus::Interrupted
                    | TurnStatus::TokenLimit
                    | TurnStatus::TurnLimit => AgentState::Error,
                };
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = matches!(
                    status,
                    TurnStatus::Failed | TurnStatus::TokenLimit | TurnStatus::TurnLimit
                );
                if self.pending_failure {
                    self.failure_at = Some(*at);
                }
                self.last_turn_completed_at = Some(*at);
                self.last_turn_status = Some(*status);
            }
            ThreadEvent::UsageLimitHit {
                reset_at,
                auto_resume,
                ..
            } => {
                self.set_phase_under_hands(Phase::RateLimited, Self::limit_state(*auto_resume));
                self.usage_limit = Some(UsageLimit {
                    reset_at: *reset_at,
                    auto_resume: *auto_resume,
                });
                self.pending_failure = false;
            }
            ThreadEvent::LimitAutoResumeSet { auto_resume, .. } => {
                if let Some(limit) = &mut self.usage_limit {
                    limit.auto_resume = *auto_resume;
                }
                if matches!(self.phase, Phase::RateLimited) {
                    self.agent_state = Self::limit_state(*auto_resume);
                }
            }
            ThreadEvent::LimitResumeReleased { .. } => {
                // The pause's turn was already recorded and counted; it starts
                // running now, so only the phase and the limit clear. A hand
                // still up keeps the thread waiting on the person over it.
                self.set_phase_under_hands(Phase::Running, AgentState::Thinking);
                self.usage_limit = None;
                self.pending_failure = false;
            }
            ThreadEvent::HostLost { at } => {
                self.host_unreachable = true;
                self.host_lost_at = Some(*at);
                self.agent_state = AgentState::Unreachable;
            }
            ThreadEvent::HostRestored { .. } => {
                self.host_unreachable = false;
                self.agent_state = self.restored_agent_state();
            }
            ThreadEvent::FailureRaised { at } => {
                self.pending_failure = true;
                self.failure_at = Some(*at);
                self.agent_state = AgentState::Error;
            }
            ThreadEvent::MessageReceived { source, at } => match source {
                MessageSource::User => {
                    self.last_user_message_at = Some(*at);
                    self.last_user_authored_at = Some(*at);
                    // Only a message the person wrote ends a snooze.
                    self.unsnooze(*at);
                    self.clear_override(*at);
                }
                MessageSource::Automatic | MessageSource::Subagent => {
                    self.last_user_message_at = Some(*at);
                    self.clear_override(*at);
                }
                // A guest's message waits as a request; the request count is
                // what raises the hand.
                MessageSource::Guest => {}
            },
            ThreadEvent::GuestRequestAdded { request_id, .. } => {
                if self.guest_requests.insert(request_id.clone()) {
                    self.pending_guest_requests = self.pending_guest_requests.saturating_add(1);
                }
            }
            ThreadEvent::GuestRequestRemoved { request_id, .. } => {
                if self.guest_requests.remove(request_id) {
                    self.pending_guest_requests = self.pending_guest_requests.saturating_sub(1);
                }
            }
            // Legacy placement events keep decoding with the meanings ADR-056
            // records.
            ThreadEvent::ManualMove { tab, pinned, at } => match tab {
                ThreadTab::Settled => {
                    self.settle(*at);
                    self.visit(*at);
                }
                ThreadTab::Done => {
                    if self.is_settled() {
                        self.unsettle(Some(*at));
                    }
                    if self.legacy_pin {
                        self.unpin();
                    }
                }
                ThreadTab::Working => {
                    self.pending_failure = false;
                    if *pinned {
                        self.pin(None, *at, true);
                    } else {
                        if self.is_settled() {
                            self.unsettle(Some(*at));
                        }
                        if self.legacy_pin {
                            self.unpin();
                        }
                    }
                }
            },
            ThreadEvent::Acknowledge { at } => {
                self.visit(*at);
                if !self.phase.is_active() && !self.pending_approval {
                    self.pending_failure = false;
                }
            }
            ThreadEvent::Reopen { at } => {
                self.unsettle(Some(*at));
                self.pending_failure = false;
            }
            ThreadEvent::Snooze { until, at } => match until {
                Some(until) => {
                    self.snoozed_until = Some(*until);
                    self.snoozed_at = Some(*at);
                }
                None => self.unsnooze(*at),
            },
            ThreadEvent::Wake { at } => self.unsnooze(*at),
            ThreadEvent::Unsnoozed { at, .. } => self.unsnooze(*at),
            ThreadEvent::BranchMerged { .. }
            | ThreadEvent::PrClosed { .. }
            | ThreadEvent::PrWatchStarted { .. }
            | ThreadEvent::PrWatchStopped { .. } => {}
            // A harness switch lands between turns. It changes which provider
            // runs next, never the thread's placement.
            ThreadEvent::HarnessSwitched { .. } => {
                // A limit belonged to the provider the thread just left. The
                // new harness has its own account and reset, so the old
                // countdown must not keep the thread paused after the switch.
                if matches!(self.phase, Phase::RateLimited) {
                    self.phase = Phase::Idle;
                    self.agent_state = AgentState::Idle;
                    self.usage_limit = None;
                    self.pending_failure = false;
                }
            }
            ThreadEvent::Settled { settled_at, .. } => self.settle(*settled_at),
            ThreadEvent::Unsettled {
                restore,
                restore_unsettled_at,
                at,
            } => {
                let unsettled_at = if *restore {
                    *restore_unsettled_at
                } else {
                    Some(*at)
                };
                self.unsettle(unsettled_at);
            }
            ThreadEvent::Pinned { order_key, at } => self.pin(order_key.clone(), *at, false),
            ThreadEvent::Unpinned { .. } => self.unpin(),
            ThreadEvent::PinReordered { order_key, .. } => {
                if self.pinned() {
                    self.pin_order_key = Some(order_key.clone());
                }
            }
            ThreadEvent::ActiveReordered { order_key, .. } => {
                if !self.pinned() && !self.is_settled() {
                    self.active_order_key = Some(order_key.clone());
                }
            }
            ThreadEvent::AutoSettleSet { enabled, at } => {
                self.auto_settle_disabled_at = if *enabled { None } else { Some(*at) };
            }
            ThreadEvent::Visited { at } => self.visit(*at),
            ThreadEvent::Archived { at } => self.archive(*at),
            ThreadEvent::Unarchived { at } => self.unarchive(*at),
            ThreadEvent::MarkedUnread { .. } => self.mark_unread(),
        }

        if !self.is_settled() {
            self.archived_at = None;
            self.archived_from_settled = false;
        }
        if was_working && !is_working(&self) {
            self.returned_at = Some(at);
        }
        self
    }
}

/// Whether a thread is working: a turn is running or queued, or background
/// work it waits on holds its completion, and no hand is raised (T3's
/// `isThreadWorking`).
///
/// Background work (a watched pull request, a subagent child still working)
/// parks a finished thread in Working the way T3's `idle` runtime does,
/// except while a failure waits to be seen (`pending_failure`: a failed turn,
/// a token or turn limit, a raised failure), which T3 shows as failed
/// instead (`hasUnseenRunFailure` comes before background work). A
/// rate-limited thread is not working even with auto-resume armed, and a
/// thread that never ran is not working either: it is Active.
pub fn is_working(state: &ThreadState) -> bool {
    is_working_with_background(state, state.background_work)
}

/// [`is_working`] as it would read if `background` were the live
/// background-work fact. The daemon uses it to work out, before it records
/// anything, whether a child's own background work keeps it (and so its
/// parent) working.
pub fn is_working_with_background(state: &ThreadState, background: bool) -> bool {
    if state.pending_approval || state.pending_question || state.pending_guest_requests > 0 {
        return false;
    }
    match state.phase {
        Phase::Queued | Phase::Running => true,
        Phase::RateLimited | Phase::AwaitingApproval => false,
        Phase::Idle | Phase::Completed { .. } => {
            // Derived from the failure flag itself, not a list of turn
            // outcomes, so every terminal failure that raises it shows.
            background && !state.pending_failure
        }
    }
}

/// Whether the thread asks the person for something right now.
pub fn is_actionable(state: &ThreadState) -> bool {
    state.pending_approval
        || state.pending_question
        || state.pending_failure
        || state.pending_guest_requests > 0
        || state.host_unreachable
        || (matches!(state.phase, Phase::RateLimited)
            && state
                .usage_limit
                .as_ref()
                .is_none_or(|limit| !limit.auto_resume))
}

/// Working, including T3's 2-second exit grace.
///
/// The grace holds a thread that just stopped working in the Working section
/// so a continuation that starts moments later does not flap the row. It is
/// suppressed when the thread is actionable or paused by a limit, when its
/// placement changed after it stopped, when it is pinned, settled or snoozed,
/// and when the run it finished completed [`LifecycleSettings::stale_working_bypass`] or more ago.
pub fn working_with_grace(
    state: &ThreadState,
    now: DateTime<Utc>,
    settings: &LifecycleSettings,
) -> bool {
    if is_working(state) {
        return true;
    }
    let Some(returned_at) = state.returned_at else {
        return false;
    };
    // A limit pause is not a finished run that a continuation follows within
    // seconds; it waits for its reset.
    if is_actionable(state)
        || matches!(state.phase, Phase::RateLimited)
        || state.pinned()
        || state.is_settled()
        || effective_snoozed(state, now)
        || state
            .placement_changed_at
            .is_some_and(|changed| changed >= returned_at)
    {
        return false;
    }
    if state
        .last_turn_completed_at
        .is_some_and(|completed| now - completed >= settings.stale_working_bypass)
    {
        return false;
    }
    // A clock behind the return time reads as zero elapsed: the row must not
    // flicker out of Working because of skew.
    let elapsed = (now - returned_at).max(Duration::zero());
    elapsed < settings.working_exit_grace
}

/// Whether a hand went up that shows a snoozed thread early (T3's
/// `threadRaisedHandWhileSnoozed`).
///
/// An approval or a waiting guest message always does. A question does only
/// when it was asked after the snooze (snoozing an open question means "ask me
/// later"). A failure does only when it is newer than the snooze. A run
/// completing never does.
pub fn raised_hand_while_snoozed(state: &ThreadState) -> bool {
    let after_snooze = |at: Option<DateTime<Utc>>| match (state.snoozed_at, at) {
        (None, _) | (_, None) => true,
        (Some(snoozed_at), Some(at)) => at > snoozed_at,
    };
    if state.pending_approval || state.pending_guest_requests > 0 {
        return true;
    }
    if state.pending_question && after_snooze(state.question_asked_at) {
        return true;
    }
    if state.pending_failure && after_snooze(state.failure_at) {
        return true;
    }
    state.host_unreachable && after_snooze(state.host_lost_at)
}

/// Whether the stored snooze is in effect at `now` (T3's `effectiveSnoozed`).
///
/// The stored snooze is never erased by a raised hand: once the hand is dealt
/// with, the thread goes back to Snoozed until its time.
pub fn effective_snoozed(state: &ThreadState, now: DateTime<Utc>) -> bool {
    match state.snoozed_until {
        Some(until) if until > now => !raised_hand_while_snoozed(state),
        _ => false,
    }
}

/// When the stored snooze woke, or `None` while it has not (T3's
/// `threadWokeAt`).
///
/// A raised hand wakes the thread early, at the failure or question that
/// raised it (falling back to when it was snoozed); otherwise the snooze
/// wakes at its time once that has passed. An explicit wake clears the
/// stored snooze, so it has no wake time to report.
pub fn woke_at(state: &ThreadState, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let until = state.snoozed_until?;
    if raised_hand_while_snoozed(state) {
        let failed = state.failure_at.filter(|at| {
            state.pending_failure && state.snoozed_at.is_none_or(|snoozed| *at > snoozed)
        });
        let asked = state.question_asked_at.filter(|at| {
            state.pending_question && state.snoozed_at.is_some_and(|snoozed| *at > snoozed)
        });
        return match (failed, asked) {
            (Some(failed), Some(asked)) => Some(failed.max(asked)),
            (Some(edge), None) | (None, Some(edge)) => Some(edge),
            (None, None) => state.snoozed_at,
        };
    }
    (until <= now).then_some(until)
}

/// Alias of [`effective_snoozed`] kept for readers that only ask "hidden?".
pub fn is_snoozed(state: &ThreadState, now: DateTime<Utc>) -> bool {
    effective_snoozed(state, now)
}

/// Whether a user message is waiting for its turn to start (T3's
/// `hasQueuedTurnStart`), bounded both ways by
/// [`QUEUED_TURN_START_GRACE`] so a skewed or failed start cannot hold the
/// thread forever.
pub fn has_queued_turn_start(state: &ThreadState, now: DateTime<Utc>) -> bool {
    if matches!(state.phase, Phase::Queued) {
        return true;
    }
    let Some(message_at) = state.last_user_message_at else {
        return false;
    };
    if (now - message_at).abs() > QUEUED_TURN_START_GRACE {
        return false;
    }
    [
        state.last_turn_requested_at,
        state.last_turn_started_at,
        state.last_turn_completed_at,
    ]
    .into_iter()
    .flatten()
    .all(|at| at < message_at)
}

/// Whether the person may snooze the thread now (T3's `canSnooze`).
///
/// Refused while an approval or a guest message waits (either would wake it
/// at once) and while a turn is about to start. An open question may be
/// snoozed: that means "ask me later".
pub fn can_snooze(state: &ThreadState, now: DateTime<Utc>) -> bool {
    !state.pending_approval
        && state.pending_guest_requests == 0
        && !has_queued_turn_start(state, now)
}

/// Why a manual settle is refused (T3's settle preconditions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleRefusal {
    /// A turn is running or queued.
    Running,
    /// An approval is waiting.
    ApprovalPending,
    /// A blocking question is waiting.
    QuestionPending,
}

/// The lifecycle half of the settle preconditions; the daemon adds the
/// queued-message check it alone can see.
pub fn settle_refusal(state: &ThreadState) -> Option<SettleRefusal> {
    if state.pending_approval {
        Some(SettleRefusal::ApprovalPending)
    } else if state.pending_question {
        Some(SettleRefusal::QuestionPending)
    } else if state.phase.is_active() {
        Some(SettleRefusal::Running)
    } else {
        None
    }
}

/// Whether a usage-limit pause will resume on its own. Only an armed resume
/// holds a thread out of auto-settle; a limit with no reset or a cancelled
/// resume waits on the person like any idle thread.
fn auto_resume_armed(state: &ThreadState) -> bool {
    matches!(state.phase, Phase::RateLimited)
        && state
            .usage_limit
            .as_ref()
            .is_some_and(|limit| limit.auto_resume)
}

/// How long a closed pull request's read counts as current.
///
/// A closed PR can be reopened, so the sweep settles a thread on "closed"
/// only from a read this recent; an older cached close is read again first.
pub const CLOSED_PULL_REQUEST_CONFIRM_WINDOW: Duration = Duration::minutes(2);

/// What the daemon knows about one linked pull request's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestLinkState {
    /// Not read yet, or the last read failed.
    Unknown,
    /// Open (or a draft) at the last read. Never cached across reads.
    Open,
    /// Merged. Final.
    Merged {
        /// When it merged, if the forge said.
        at: Option<DateTime<Utc>>,
    },
    /// Closed without merging. It can be reopened.
    Closed {
        /// When it closed, if the forge said.
        at: Option<DateTime<Utc>>,
        /// When the daemon last read it as closed.
        checked_at: DateTime<Utc>,
    },
}

impl PullRequestLinkState {
    /// When the PR ended (T3 Code's `linkTerminalAtMs`), or `None` while it
    /// has not ended or its forge gave no time.
    pub fn ended_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Merged { at } | Self::Closed { at, .. } => *at,
            Self::Unknown | Self::Open => None,
        }
    }

    fn ended(&self) -> bool {
        matches!(self, Self::Merged { .. } | Self::Closed { .. })
    }
}

/// One stored link, as the auto-settle rules see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullRequestLinkFact {
    /// When the thread linked the PR.
    pub linked_at: DateTime<Utc>,
    /// What the daemon knows about the PR.
    pub state: PullRequestLinkState,
}

/// What a thread's links say about settling it from a pull request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PullRequestOutcome {
    /// No link counts: none is stored, or every one was linked after its PR
    /// had already ended.
    #[default]
    None,
    /// A counted link is open or its state is unknown, so only inactivity
    /// can settle the thread.
    NotEnded,
    /// Every counted link ended; this is the one that ended last.
    Ended(PullRequestLinkState),
}

/// Reduces a thread's links to the one outcome that decides (T3 Code's
/// `settlementPullRequestLinks` and the start of `resolveAutoSettlementAt`).
///
/// A link added after its PR merged or closed records finished work, not an
/// outcome the thread waits on, so it is ignored (an ended PR with no time
/// counts as having ended before the link). Any open or unknown link means
/// the work has not finished. Otherwise the link that ended last decides.
pub fn pull_request_outcome(links: &[PullRequestLinkFact]) -> PullRequestOutcome {
    let counted = links.iter().filter(|link| {
        !link.state.ended()
            || link
                .state
                .ended_at()
                .is_some_and(|ended| ended >= link.linked_at)
    });
    let mut latest: Option<PullRequestLinkState> = None;
    for link in counted {
        if !link.state.ended() {
            return PullRequestOutcome::NotEnded;
        }
        // A later end replaces the current pick; a tie keeps the first, as
        // T3's reduce does.
        if latest.is_none_or(|current| link.state.ended_at() > current.ended_at()) {
            latest = Some(link.state);
        }
    }
    latest.map_or(PullRequestOutcome::None, PullRequestOutcome::Ended)
}

/// What the daemon knows about a thread's pull-request links.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkFacts {
    /// The thread has at least one stored pull-request link.
    pub has_link: bool,
    /// A pull request or branch is being watched for this thread.
    pub watched: bool,
    /// What the links say about settling from a merge or a close.
    pub pull_request: PullRequestOutcome,
}

/// Whether the sweep may consider the thread at all (T3's
/// `isAutoSettlementCandidate`).
pub fn is_auto_settlement_candidate(
    state: &ThreadState,
    links: LinkFacts,
    now: DateTime<Utc>,
) -> bool {
    state.settled_override.is_none()
        && state.pinned_at.is_none()
        && state.auto_settle_disabled_at.is_none()
        && !state.pending_approval
        && !state.pending_question
        && state.pending_guest_requests == 0
        && !state.phase.is_active()
        && !auto_resume_armed(state)
        && !state.background_work
        && !links.watched
        && !has_queued_turn_start(state, now)
        && !effective_snoozed(state, now)
}

/// The thread's last activity (T3's `threadActivityAtMs`): the latest of the
/// last user-role message and the last turn's request, start and completion,
/// floored at the thread's creation.
pub fn activity_anchor(state: &ThreadState) -> DateTime<Utc> {
    [
        state.last_user_message_at,
        state.last_turn_requested_at,
        state.last_turn_started_at,
        state.last_turn_completed_at,
    ]
    .into_iter()
    .flatten()
    .fold(state.created_at, DateTime::max)
}

/// The moment inactivity is measured from: [`activity_anchor`], pushed later
/// by the last early snooze wake and a snooze timer that already passed.
pub fn inactivity_anchor(state: &ThreadState, now: DateTime<Utc>) -> DateTime<Utc> {
    let activity = activity_anchor(state);
    let timer_wake = state.snoozed_until.filter(|until| *until <= now);
    [state.last_snooze_wake_at, timer_wake]
        .into_iter()
        .flatten()
        .fold(activity, DateTime::max)
}

/// Whether an ended pull request settles the thread (T3's
/// `pullRequestSettles`).
///
/// A closed PR always does and a merged one does when "settle on merge" is
/// on, but only when it ended at or after the later of the thread's creation
/// and the last message the person wrote: a PR that ended before they came
/// back to the thread does not put it away. A close settles only from a read
/// within [`CLOSED_PULL_REQUEST_CONFIRM_WINDOW`], so a reopen is noticed.
pub fn pull_request_settles(
    state: &ThreadState,
    pull_request: PullRequestLinkState,
    now: DateTime<Utc>,
    settle_on_merge: bool,
) -> bool {
    let ended_at = match pull_request {
        PullRequestLinkState::Merged { at } if settle_on_merge => at,
        PullRequestLinkState::Closed { at, checked_at }
            if now - checked_at <= CLOSED_PULL_REQUEST_CONFIRM_WINDOW =>
        {
            at
        }
        _ => return false,
    };
    let user_anchor = state
        .last_user_authored_at
        .map_or(state.created_at, |authored| authored.max(state.created_at));
    ended_at.is_some_and(|ended| ended >= user_anchor)
}

/// Whether the sweep should read a cached close again before deciding: the
/// thread would settle from a closed PR whose last read is too old to trust.
pub fn needs_close_confirmation(
    state: &ThreadState,
    links: LinkFacts,
    now: DateTime<Utc>,
    settings: &ThreadLifecycleSettings,
) -> bool {
    let PullRequestOutcome::Ended(PullRequestLinkState::Closed { at, checked_at }) =
        links.pull_request
    else {
        return false;
    };
    now - checked_at > CLOSED_PULL_REQUEST_CONFIRM_WINDOW
        && auto_settlement_enabled(settings)
        && is_auto_settlement_candidate(state, links, now)
        && pull_request_settles(
            state,
            PullRequestLinkState::Closed {
                at,
                checked_at: now,
            },
            now,
            settings.settle_on_merge,
        )
}

/// Whether any automatic settling is on (T3's `autoSettlementConfigured`):
/// with inactivity at Never and "settle on merge" off, nothing settles on
/// its own, not even a closed PR.
pub fn auto_settlement_enabled(settings: &ThreadLifecycleSettings) -> bool {
    settings.settle_on_merge || settings.auto_settle_after_days.is_some()
}

/// When the sweep should settle the thread, or `None` (T3's
/// `resolveAutoSettlementAt`).
///
/// A linked PR that merged or closed after the person's last message settles
/// the thread at once ([`pull_request_settles`]). Otherwise it settles after
/// the configured days of inactivity, unless "keep threads with a pull
/// request" holds it. Either way the answer is backdated to the thread's last
/// activity, so the Settled list sorts by when the thread actually went
/// quiet: [`activity_anchor`] for a PR, [`inactivity_anchor`] for inactivity.
pub fn resolve_auto_settlement_at(
    state: &ThreadState,
    links: LinkFacts,
    now: DateTime<Utc>,
    settings: &ThreadLifecycleSettings,
) -> Option<DateTime<Utc>> {
    if !auto_settlement_enabled(settings) || !is_auto_settlement_candidate(state, links, now) {
        return None;
    }
    if let PullRequestOutcome::Ended(pull_request) = links.pull_request
        && pull_request_settles(state, pull_request, now, settings.settle_on_merge)
    {
        return Some(activity_anchor(state));
    }
    if settings.keep_pull_requests && links.has_link {
        return None;
    }
    let days = settings.auto_settle_after_days?;
    let anchor = inactivity_anchor(state, now);
    (anchor < now - Duration::days(i64::from(days))).then_some(anchor)
}

/// Whether a turn finished after the person last opened the thread.
pub fn is_unread(state: &ThreadState) -> bool {
    match (state.last_turn_completed_at, state.last_visited_at) {
        (Some(completed), Some(visited)) => completed > visited,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The section the thread belongs in (T3's sidebar precedence).
pub fn section(
    state: &ThreadState,
    now: DateTime<Utc>,
    settings: &LifecycleSettings,
) -> ThreadSection {
    if effective_snoozed(state, now) {
        ThreadSection::Snoozed
    } else if state.is_settled() {
        ThreadSection::Settled
    } else if state.pinned() {
        ThreadSection::Pinned
    } else if working_with_grace(state, now, settings) {
        ThreadSection::Working
    } else {
        ThreadSection::Active
    }
}

/// The legacy tab for clients written before ADR-056: Working when working,
/// Settled when settled, otherwise Done.
pub fn tab_for(state: &ThreadState, now: DateTime<Utc>, settings: &LifecycleSettings) -> ThreadTab {
    if working_with_grace(state, now, settings) {
        ThreadTab::Working
    } else if state.is_settled() {
        ThreadTab::Settled
    } else {
        ThreadTab::Done
    }
}

/// Whether a thread is raising a hand, or finished work the person has not
/// seen and has not put away. An archived thread never does.
pub fn needs_attention(
    state: &ThreadState,
    now: DateTime<Utc>,
    settings: &LifecycleSettings,
) -> bool {
    if state.is_archived() {
        return false;
    }
    if is_actionable(state) {
        return true;
    }
    is_unread(state) && !state.is_settled() && !working_with_grace(state, now, settings)
}

/// Whether `key` is a valid fractional order key: lowercase `a`-`z`, not
/// ending in `a` (no room would be left before it), at most
/// [`MAX_ORDER_KEY_LEN`] long. Matches T3's `isValidPinOrderKey`.
pub fn is_valid_order_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_ORDER_KEY_LEN
        && key.bytes().all(|byte| byte.is_ascii_lowercase())
        && !key.ends_with('a')
}

/// Where a message came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    /// The thread's owner typed it.
    User,
    /// A linked guest or another account.
    Guest,
    /// A child subagent reporting progress (logs before ADR-056; new reports
    /// are [`Self::Automatic`]).
    Subagent,
    /// Sent on the owner's behalf by rein: a scheduled fire, a pull-request
    /// watch wake or a subagent report. It does not end a snooze.
    Automatic,
}

/// Why a snooze ended early.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsnoozeReason {
    /// The person woke it.
    User,
}

/// Leaves a `false` flag out of a stored event, so events from before the
/// flag existed and events without it read and write the same.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// An append to a thread's lifecycle log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ThreadEvent {
    /// A turn was requested and waits to start.
    TurnQueued {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A turn started; this also clears a stored settlement override.
    TurnStarted {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The thread moved to another harness between turns.
    ///
    /// Lifecycle placement does not change: the switch happens between turns,
    /// after the last one settled and before the next one starts. The event is
    /// journaled so the transcript can show where the provider changed.
    HarnessSwitched {
        /// Harness the thread ran on until now.
        from: HarnessKind,
        /// Harness the next turn runs on.
        to: HarnessKind,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The harness reported a finer-grained agent state.
    AgentStateChanged {
        /// New state.
        state: AgentState,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// An earlier prompt was edited: this many turns left the conversation.
    ///
    /// The thread is finished again rather than left Working. A rewind never
    /// moves a thread between sections by itself.
    Rewound {
        /// Turns removed, including the edited one.
        removed_turns: u32,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// An approval hand was raised.
    ApprovalRequested {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// An approval hand was answered.
    ApprovalResolved {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The harness asked a question.
    QuestionAsked {
        /// Event time.
        at: DateTime<Utc>,
        /// When the question was first asked, for a hand the daemon raises
        /// again over a turn boundary (ADR-151): it is the same question, so
        /// it is no newer than a snooze made after it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_asked_at: Option<DateTime<Utc>>,
    },
    /// A question was answered. A person's answer ends a snooze, as in T3.
    QuestionAnswered {
        /// Event time.
        at: DateTime<Utc>,
        /// rein closed the question without the person: it timed out, the
        /// subagent that asked was cleaned up, or a restart ended it
        /// (ADR-151). Such a closure does not end a snooze.
        #[serde(default, skip_serializing_if = "is_false")]
        automatic: bool,
    },
    /// A turn finished.
    TurnCompleted {
        /// Outcome.
        status: TurnStatus,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The provider reported a usage limit.
    UsageLimitHit {
        /// Reset time, if known.
        reset_at: Option<DateTime<Utc>>,
        /// Whether auto-resume is armed.
        auto_resume: bool,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Auto-resume was armed or cancelled while rate limited.
    LimitAutoResumeSet {
        /// New setting.
        auto_resume: bool,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A prompt the pause was holding was released to run.
    ///
    /// This is not a new turn: the turn it belongs to was recorded when the
    /// person sent it, before the limit paused it, so the turn count and the
    /// turn's own rows stay as they are. The thread leaves `RateLimited` for
    /// `Running` only.
    LimitResumeReleased {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The host became unreachable.
    HostLost {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The host came back.
    HostRestored {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A failure raised a hand without completing the turn.
    FailureRaised {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A message arrived from the owner, a guest, or rein on the owner's
    /// behalf.
    MessageReceived {
        /// Who sent it.
        source: MessageSource,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A guest submitted a message that waits for the owner (ADR-044).
    GuestRequestAdded {
        /// The request that joined the queue.
        request_id: String,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A waiting guest message was sent or dismissed.
    GuestRequestRemoved {
        /// The request that left the queue.
        request_id: String,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy (ADR-004): the user moved the thread by hand.
    ///
    /// Replayed as ADR-056 records: Settled settles and marks the thread
    /// visited; Done un-settles a settled thread; Working with `pinned` pins
    /// until the next turn starts.
    ManualMove {
        /// Destination tab.
        tab: ThreadTab,
        /// Whether to pin an idle thread in Working.
        pinned: bool,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy (ADR-004): replayed as a visit.
    Acknowledge {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy (ADR-004): replayed as an un-settle.
    Reopen {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The user snoozed the thread.
    Snooze {
        /// Wake time; `None` ends the snooze.
        until: Option<DateTime<Utc>>,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The snooze was ended explicitly.
    Wake {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy: never written; no change on replay.
    BranchMerged {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy: never written; no change on replay.
    PrClosed {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy: never written; no change on replay.
    PrWatchStarted {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// Legacy: never written; no change on replay.
    PrWatchStopped {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The thread settled (ADR-056).
    ///
    /// Clears the pin, both order keys and the snooze.
    Settled {
        /// When it counts as settled; the sweep backdates this to the
        /// thread's last activity.
        settled_at: DateTime<Utc>,
        /// Placed by rein rather than the person: the auto-settle sweep, or
        /// an import landing Settled. Only a settle without it (and without
        /// `migrated`) counts as a placement by hand.
        #[serde(default)]
        auto: bool,
        /// Written by the one-time `lifecycle_v2` migration.
        #[serde(default)]
        migrated: bool,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The person brought the thread back from Settled.
    Unsettled {
        /// Restore `unsettled_at` to `restore_unsettled_at` (an Undo) instead
        /// of stamping the event time.
        #[serde(default)]
        restore: bool,
        /// The value to restore when `restore` is set.
        #[serde(default)]
        restore_unsettled_at: Option<DateTime<Utc>>,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The thread was pinned. Pinning a settled thread makes it Active.
    Pinned {
        /// Order inside Pinned; `None` keeps the current key.
        #[serde(default)]
        order_key: Option<String>,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The pin was removed.
    Unpinned {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// A pinned thread moved inside Pinned.
    PinReordered {
        /// New order key.
        order_key: String,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// An Active thread moved inside Active.
    ActiveReordered {
        /// New order key.
        order_key: String,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// This thread's auto-settle was set to Follow (`enabled`) or Never.
    AutoSettleSet {
        /// Follow the machine settings.
        enabled: bool,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The snooze ended early.
    Unsnoozed {
        /// Why.
        reason: UnsnoozeReason,
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The person opened the thread.
    Visited {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The thread was archived: out of every list until it is restored.
    ///
    /// One that was not settled settles with it, in the same event, which
    /// clears the pin, both order keys and the snooze.
    Archived {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The thread came back from the archive, to Settled if it was settled
    /// before and to Active otherwise.
    Unarchived {
        /// Event time.
        at: DateTime<Utc>,
    },
    /// The last finished run was marked as not seen yet.
    MarkedUnread {
        /// Event time.
        at: DateTime<Utc>,
    },
}

/// What a stored event that 2.9.1 does not know is written as, so that it can
/// still open the journal after a rollback. It ignores the extra field: an
/// archived thread is settled there, and one marked unread is only visited.
const ARCHIVED: &str = "archived";
const UNARCHIVED: &str = "unarchived";
const MARKED_UNREAD: &str = "marked_unread";

impl ThreadEvent {
    /// The event as the journal stores it. Read it with [`Self::from_stored`].
    ///
    /// 2.9.1 refuses to start over a single event type it does not know, so the
    /// three added since are written as one it does, plus a field that says
    /// what they are.
    pub fn to_stored(&self) -> serde_json::Result<String> {
        let (flag, stand_in) = match self {
            Self::Archived { at } => (
                ARCHIVED,
                Self::Settled {
                    settled_at: *at,
                    auto: true,
                    migrated: false,
                    at: *at,
                },
            ),
            Self::Unarchived { at } => (
                UNARCHIVED,
                Self::Unsettled {
                    restore: false,
                    restore_unsettled_at: None,
                    at: *at,
                },
            ),
            Self::MarkedUnread { at } => (MARKED_UNREAD, Self::Visited { at: *at }),
            other => return serde_json::to_string(other),
        };
        let mut value = serde_json::to_value(&stand_in)?;
        value[flag] = true.into();
        serde_json::to_string(&value)
    }

    /// Reads what [`Self::to_stored`] wrote, and the plain form that builds
    /// between 2.9.1 and it stored.
    pub fn from_stored(json: &str) -> serde_json::Result<Self> {
        let event: Self = serde_json::from_str(json)?;
        // The flags are only ever on these, and nearly every event is another.
        if !matches!(
            event,
            Self::Settled { .. } | Self::Unsettled { .. } | Self::Visited { .. }
        ) {
            return Ok(event);
        }
        let value: serde_json::Value = serde_json::from_str(json)?;
        let is = |flag: &str| value[flag].as_bool() == Some(true);
        let at = event.at();
        Ok(match event {
            Self::Settled { .. } if is(ARCHIVED) => Self::Archived { at },
            Self::Unsettled { .. } if is(UNARCHIVED) => Self::Unarchived { at },
            Self::Visited { .. } if is(MARKED_UNREAD) => Self::MarkedUnread { at },
            other => other,
        })
    }

    /// The event's timestamp.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::TurnQueued { at }
            | Self::TurnStarted { at }
            | Self::HarnessSwitched { at, .. }
            | Self::AgentStateChanged { at, .. }
            | Self::Rewound { at, .. }
            | Self::ApprovalRequested { at }
            | Self::ApprovalResolved { at }
            | Self::QuestionAsked { at, .. }
            | Self::QuestionAnswered { at, .. }
            | Self::TurnCompleted { at, .. }
            | Self::UsageLimitHit { at, .. }
            | Self::LimitAutoResumeSet { at, .. }
            | Self::LimitResumeReleased { at }
            | Self::HostLost { at }
            | Self::HostRestored { at }
            | Self::FailureRaised { at }
            | Self::MessageReceived { at, .. }
            | Self::GuestRequestAdded { at, .. }
            | Self::GuestRequestRemoved { at, .. }
            | Self::ManualMove { at, .. }
            | Self::Acknowledge { at }
            | Self::Reopen { at }
            | Self::Snooze { at, .. }
            | Self::Wake { at }
            | Self::BranchMerged { at }
            | Self::PrClosed { at }
            | Self::PrWatchStarted { at }
            | Self::PrWatchStopped { at }
            | Self::Settled { at, .. }
            | Self::Unsettled { at, .. }
            | Self::Pinned { at, .. }
            | Self::Unpinned { at }
            | Self::PinReordered { at, .. }
            | Self::ActiveReordered { at, .. }
            | Self::AutoSettleSet { at, .. }
            | Self::Unsnoozed { at, .. }
            | Self::Visited { at }
            | Self::Archived { at }
            | Self::Unarchived { at }
            | Self::MarkedUnread { at } => *at,
        }
    }

    /// Whether the event was added by ADR-056 or after it (an older daemon
    /// cannot decode it, which is why downgrading is unsupported).
    pub fn is_lifecycle_v2(&self) -> bool {
        matches!(
            self,
            Self::Settled { .. }
                | Self::Unsettled { .. }
                | Self::Pinned { .. }
                | Self::Unpinned { .. }
                | Self::PinReordered { .. }
                | Self::ActiveReordered { .. }
                | Self::AutoSettleSet { .. }
                | Self::Unsnoozed { .. }
                | Self::Visited { .. }
                | Self::Archived { .. }
                | Self::Unarchived { .. }
                | Self::MarkedUnread { .. }
        )
    }

    /// Whether the event only says what the person has seen.
    fn is_visit(&self) -> bool {
        matches!(self, Self::Visited { .. } | Self::MarkedUnread { .. })
    }

    /// Whether the event only places the thread (never counts as activity).
    pub fn is_placement(&self) -> bool {
        matches!(
            self,
            Self::ManualMove { .. }
                | Self::Acknowledge { .. }
                | Self::Reopen { .. }
                | Self::Snooze { .. }
                | Self::Wake { .. }
                | Self::BranchMerged { .. }
                | Self::PrClosed { .. }
                | Self::PrWatchStarted { .. }
                | Self::PrWatchStopped { .. }
        ) || (self.is_lifecycle_v2() && !self.is_visit())
    }

    /// Whether the event is the person placing the thread by hand.
    fn is_user_placement(&self) -> bool {
        match self {
            Self::Settled { auto, migrated, .. } => !auto && !migrated,
            Self::AutoSettleSet { .. } | Self::Unsnoozed { .. } => false,
            Self::ManualMove { .. }
            | Self::Reopen { .. }
            | Self::Unsettled { .. }
            | Self::Pinned { .. }
            | Self::Unpinned { .. }
            | Self::PinReordered { .. }
            | Self::ActiveReordered { .. }
            | Self::Archived { .. }
            | Self::Unarchived { .. } => true,
            _ => false,
        }
    }
}

/// Replays a log from an initial state.
pub fn apply_all(state: ThreadState, events: &[ThreadEvent]) -> ThreadState {
    events.iter().fold(state, |state, event| state.apply(event))
}

#[cfg(test)]
mod stored_tests {
    use super::*;

    /// 2.9.1 opens a journal only when it knows every event type in it, and a
    /// rollback is what somebody reaches for when an update goes wrong.
    #[test]
    fn events_newer_than_2_9_1_are_stored_as_ones_it_knows() {
        let at = Utc::now();
        for (event, known_as) in [
            (ThreadEvent::Archived { at }, "settled"),
            (ThreadEvent::Unarchived { at }, "unsettled"),
            (ThreadEvent::MarkedUnread { at }, "visited"),
        ] {
            let stored = event.to_stored().expect("stored");
            let value: serde_json::Value = serde_json::from_str(&stored).expect("json");
            assert_eq!(value["type"], known_as);
            assert_eq!(ThreadEvent::from_stored(&stored).expect("read"), event);
            // What builds between 2.9.1 and this wrote still reads.
            let plain = serde_json::to_string(&event).expect("plain");
            assert_eq!(ThreadEvent::from_stored(&plain).expect("read"), event);
        }
        let settled = ThreadEvent::Settled {
            settled_at: at,
            auto: true,
            migrated: false,
            at,
        };
        for event in [
            settled,
            ThreadEvent::Visited { at },
            ThreadEvent::TurnStarted { at },
        ] {
            let stored = event.to_stored().expect("stored");
            assert_eq!(ThreadEvent::from_stored(&stored).expect("read"), event);
        }
    }
}
