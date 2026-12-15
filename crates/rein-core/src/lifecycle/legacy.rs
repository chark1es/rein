//! The lifecycle predicate of ADR-004, kept only for the `lifecycle_v2`
//! journal migration (ADR-056).
//!
//! Before ADR-056 nothing about settlement was stored: a thread was Settled
//! because the 24-hour idle rule or an acknowledgement said so at read time.
//! The migration replays each thread's log through this copy of the old rule
//! once, and writes a stored `settled` event for every thread the old rule had
//! settled, so an upgrade never moves a thread the person had put away back
//! into their Active list. Nothing else may call this module.

use chrono::{DateTime, Duration, Utc};
use rein_protocol::{ThreadTab, TurnStatus};

use super::{MessageSource, ThreadEvent};

/// The old auto-settle window.
pub const LEGACY_AUTO_SETTLE: Duration = Duration::hours(24);
const LEGACY_GRACE: Duration = Duration::seconds(2);
const LEGACY_STALE_BYPASS: Duration = Duration::seconds(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyPhase {
    Idle,
    Queued,
    Running,
    AwaitingApproval,
    Completed,
    RateLimited,
}

impl LegacyPhase {
    fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::AwaitingApproval)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LegacyManual {
    tab: ThreadTab,
    pinned: bool,
}

/// The facts the old predicate read, rebuilt from the same event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyState {
    phase: LegacyPhase,
    manual: Option<LegacyManual>,
    /// Whether the user acknowledged the last finished turn.
    pub acknowledged: bool,
    snoozed_until: Option<DateTime<Utc>>,
    /// The old inactivity clock: the newest event of any kind.
    pub last_activity: DateTime<Utc>,
    last_event_at: DateTime<Utc>,
    last_turn_completed_at: Option<DateTime<Utc>>,
    pending_approval: bool,
    pending_question: bool,
    pending_failure: bool,
    guest_requests: std::collections::BTreeSet<String>,
    host_unreachable: bool,
    auto_resume: bool,
    link_closed: bool,
    pr_watch: bool,
}

impl LegacyState {
    /// A thread that has never run a turn.
    pub fn new(at: DateTime<Utc>) -> Self {
        Self {
            phase: LegacyPhase::Idle,
            manual: None,
            acknowledged: false,
            snoozed_until: None,
            last_activity: at,
            last_event_at: at,
            last_turn_completed_at: None,
            pending_approval: false,
            pending_question: false,
            pending_failure: false,
            guest_requests: std::collections::BTreeSet::new(),
            host_unreachable: false,
            auto_resume: false,
            link_closed: false,
            pr_watch: false,
        }
    }

    /// Replays a log.
    pub fn replay(created_at: DateTime<Utc>, events: &[ThreadEvent]) -> Self {
        events
            .iter()
            .fold(Self::new(created_at), |state, event| state.apply(event))
    }

    /// Whether the old Working pin was still in effect.
    pub fn pinned(&self) -> bool {
        self.manual
            .is_some_and(|manual| manual.tab == ThreadTab::Working && manual.pinned)
    }

    /// Whether the thread had a manual Done placement (an import or a fork
    /// restored into Done, or a person moving it there).
    pub fn manually_done(&self) -> bool {
        self.manual
            .is_some_and(|manual| manual.tab == ThreadTab::Done)
    }

    /// Marks the thread as the old restore did for an import or a fork that
    /// never ran: placed in Done, its hand down.
    pub fn place_imported(&mut self) {
        if self.manual.is_none() && !self.phase.is_active() {
            self.manual = Some(LegacyManual {
                tab: ThreadTab::Done,
                pinned: false,
            });
            self.acknowledged = true;
        }
    }

    fn apply(mut self, event: &ThreadEvent) -> Self {
        let at = event.at();
        // Events added by ADR-056 never existed in a log the old daemon
        // wrote; they are ignored rather than guessed at.
        if event.is_lifecycle_v2() {
            return self;
        }
        self.last_event_at = at;
        self.last_activity = self.last_activity.max(at);
        match event {
            ThreadEvent::TurnQueued { at } => {
                self.phase = LegacyPhase::Queued;
                self.acknowledged = false;
                self.pending_failure = false;
                self.last_activity = *at;
            }
            ThreadEvent::TurnStarted { at } => {
                self.phase = LegacyPhase::Running;
                self.acknowledged = false;
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = false;
                self.host_unreachable = false;
                self.auto_resume = false;
                self.link_closed = false;
                self.manual = None;
                self.last_activity = *at;
            }
            ThreadEvent::Rewound { at, .. } => {
                self.phase = LegacyPhase::Completed;
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = false;
                self.auto_resume = false;
                self.last_activity = *at;
            }
            ThreadEvent::ApprovalRequested { at } => {
                self.phase = LegacyPhase::AwaitingApproval;
                self.pending_approval = true;
                self.acknowledged = false;
                self.last_activity = *at;
            }
            ThreadEvent::ApprovalResolved { .. } => {
                self.pending_approval = false;
                if self.phase == LegacyPhase::AwaitingApproval {
                    self.phase = LegacyPhase::Running;
                }
            }
            ThreadEvent::QuestionAsked { at, .. } => {
                self.phase = LegacyPhase::AwaitingApproval;
                self.pending_question = true;
                self.acknowledged = false;
                self.last_activity = *at;
            }
            ThreadEvent::QuestionAnswered { .. } => {
                self.pending_question = false;
                if self.phase == LegacyPhase::AwaitingApproval {
                    self.phase = LegacyPhase::Running;
                }
            }
            ThreadEvent::TurnCompleted { status, at } => {
                self.phase = LegacyPhase::Completed;
                self.acknowledged = false;
                self.pending_approval = false;
                self.pending_question = false;
                self.pending_failure = matches!(
                    status,
                    TurnStatus::Failed | TurnStatus::TokenLimit | TurnStatus::TurnLimit
                );
                self.last_turn_completed_at = Some(*at);
                self.last_activity = *at;
            }
            ThreadEvent::UsageLimitHit {
                auto_resume, at, ..
            } => {
                self.phase = LegacyPhase::RateLimited;
                self.auto_resume = *auto_resume;
                self.acknowledged = false;
                self.pending_failure = false;
                self.last_activity = *at;
            }
            ThreadEvent::LimitAutoResumeSet { auto_resume, .. } => {
                if self.phase == LegacyPhase::RateLimited {
                    self.auto_resume = *auto_resume;
                }
            }
            ThreadEvent::LimitResumeReleased { at } => {
                self.phase = LegacyPhase::Running;
                self.auto_resume = false;
                self.pending_failure = false;
                self.acknowledged = false;
                self.last_activity = *at;
            }
            ThreadEvent::HostLost { at } => {
                self.host_unreachable = true;
                self.last_activity = *at;
            }
            ThreadEvent::HostRestored { .. } => self.host_unreachable = false,
            ThreadEvent::FailureRaised { at } => {
                self.pending_failure = true;
                self.last_activity = *at;
            }
            ThreadEvent::MessageReceived { source, at } => {
                self.last_activity = *at;
                if *source == MessageSource::User {
                    self.acknowledged = false;
                }
            }
            ThreadEvent::GuestRequestAdded { request_id, at } => {
                self.guest_requests.insert(request_id.clone());
                self.acknowledged = false;
                self.last_activity = *at;
            }
            ThreadEvent::GuestRequestRemoved { request_id, at } => {
                self.guest_requests.remove(request_id);
                self.last_activity = *at;
            }
            ThreadEvent::ManualMove { tab, pinned, .. } => {
                self.manual = Some(LegacyManual {
                    tab: *tab,
                    pinned: *pinned && *tab == ThreadTab::Working,
                });
                self.acknowledged = *tab == ThreadTab::Settled;
                if *tab == ThreadTab::Working {
                    self.pending_failure = false;
                }
            }
            ThreadEvent::Acknowledge { .. } => {
                if !self.phase.is_active() && !self.pending_approval {
                    self.acknowledged = true;
                    self.pending_failure = false;
                    self.pending_question = false;
                    if self
                        .manual
                        .is_some_and(|manual| manual.tab != ThreadTab::Working)
                    {
                        self.manual = None;
                    }
                }
            }
            ThreadEvent::Reopen { .. } => {
                self.acknowledged = false;
                self.manual = None;
                self.link_closed = false;
                self.pending_failure = false;
            }
            ThreadEvent::Snooze { until, .. } => self.snoozed_until = *until,
            ThreadEvent::Wake { .. } => self.snoozed_until = None,
            ThreadEvent::BranchMerged { at } | ThreadEvent::PrClosed { at } => {
                self.link_closed = true;
                self.pr_watch = false;
                self.acknowledged = true;
                self.last_activity = *at;
            }
            ThreadEvent::PrWatchStarted { .. } => self.pr_watch = true,
            ThreadEvent::PrWatchStopped { .. } => self.pr_watch = false,
            ThreadEvent::HarnessSwitched { .. } if self.phase == LegacyPhase::RateLimited => {
                self.phase = LegacyPhase::Idle;
                self.auto_resume = false;
                self.pending_failure = false;
            }
            _ => {}
        }
        let wakes = matches!(
            event,
            ThreadEvent::ApprovalRequested { .. }
                | ThreadEvent::QuestionAsked { .. }
                | ThreadEvent::FailureRaised { .. }
                | ThreadEvent::HostLost { .. }
                | ThreadEvent::MessageReceived {
                    source: MessageSource::Guest | MessageSource::Subagent,
                    ..
                }
                | ThreadEvent::GuestRequestAdded { .. }
        );
        if wakes {
            self.snoozed_until = None;
        }
        self
    }

    fn snoozed(&self, now: DateTime<Utc>) -> bool {
        self.snoozed_until.is_some_and(|until| until > now)
    }

    fn holds_settlement(&self, now: DateTime<Utc>) -> bool {
        self.phase.is_active()
            || self.pending_approval
            || self.pending_question
            || self.pending_failure
            || !self.guest_requests.is_empty()
            || self.host_unreachable
            || self.pr_watch
            || self.snoozed(now)
            || self.pinned()
            || (self.auto_resume && self.phase == LegacyPhase::RateLimited)
    }

    /// The tab the old predicate showed at `now`.
    pub fn tab_for(&self, now: DateTime<Utc>) -> ThreadTab {
        if let Some(manual) = self.manual {
            return manual.tab;
        }
        if self.link_closed {
            return ThreadTab::Settled;
        }
        if !self.holds_settlement(now)
            && (now - self.last_activity).max(Duration::zero()) >= LEGACY_AUTO_SETTLE
        {
            return ThreadTab::Settled;
        }
        if self.host_unreachable
            && (self.phase.is_active() || self.last_turn_completed_at.is_none())
        {
            return ThreadTab::Working;
        }
        match self.phase {
            LegacyPhase::Queued | LegacyPhase::Running | LegacyPhase::AwaitingApproval => {
                ThreadTab::Working
            }
            LegacyPhase::RateLimited => {
                if self.auto_resume {
                    ThreadTab::Working
                } else {
                    ThreadTab::Done
                }
            }
            LegacyPhase::Completed => {
                if self.acknowledged {
                    ThreadTab::Settled
                } else if self.in_grace(now) {
                    ThreadTab::Working
                } else {
                    ThreadTab::Done
                }
            }
            LegacyPhase::Idle => {
                if self.acknowledged {
                    ThreadTab::Settled
                } else {
                    ThreadTab::Working
                }
            }
        }
    }

    fn in_grace(&self, now: DateTime<Utc>) -> bool {
        let Some(completed_at) = self.last_turn_completed_at else {
            return false;
        };
        let elapsed = (now - completed_at).max(Duration::zero());
        let stale = (now - self.last_event_at) > LEGACY_STALE_BYPASS;
        elapsed <= LEGACY_GRACE && !stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    fn finished() -> Vec<ThreadEvent> {
        vec![
            ThreadEvent::TurnStarted { at: at(1) },
            ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at: at(2),
            },
        ]
    }

    #[test]
    fn the_old_rule_settles_after_24_hours_or_an_acknowledgement() {
        let done = LegacyState::replay(at(0), &finished());
        assert_eq!(done.tab_for(at(10)), ThreadTab::Done);
        assert_eq!(done.tab_for(at(2 + 24 * 3600)), ThreadTab::Settled);

        let mut events = finished();
        events.push(ThreadEvent::Acknowledge { at: at(3) });
        let acknowledged = LegacyState::replay(at(0), &events);
        assert_eq!(acknowledged.tab_for(at(10)), ThreadTab::Settled);
    }

    #[test]
    fn an_old_working_pin_holds_until_the_next_turn() {
        let pinned = LegacyState::replay(
            at(0),
            &[ThreadEvent::ManualMove {
                tab: ThreadTab::Working,
                pinned: true,
                at: at(1),
            }],
        );
        assert!(pinned.pinned());
        assert_eq!(pinned.tab_for(at(30 * 3600)), ThreadTab::Working);
        let started = pinned.apply(&ThreadEvent::TurnStarted { at: at(2) });
        assert!(!started.pinned());
    }

    #[test]
    fn reopen_returns_an_acknowledged_thread_to_done() {
        let mut events = finished();
        events.push(ThreadEvent::Acknowledge { at: at(3) });
        events.push(ThreadEvent::Reopen { at: at(4) });
        assert_eq!(
            LegacyState::replay(at(0), &events).tab_for(at(10)),
            ThreadTab::Done
        );
    }
}
