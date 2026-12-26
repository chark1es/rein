//! Thread lifecycle, placement and durable event logs.
//!
//! `rein-core` is the behaviour both the daemon and the view share: the
//! stored-settlement thread lifecycle of ADR-056 and the append-only event
//! log of ADR-003. It contains no UI and no transport code.

#![deny(missing_docs)]

pub mod lifecycle;
pub mod secrets;
pub mod store;

pub use lifecycle::{
    CLOSED_PULL_REQUEST_CONFIRM_WINDOW, DEFAULT_STALE_BYPASS, DEFAULT_WORKING_EXIT_GRACE,
    FOLD_VERSION, LifecycleSettings, LinkFacts, MessageSource, Phase, PullRequestLinkFact,
    PullRequestLinkState, PullRequestOutcome, QUEUED_TURN_START_GRACE, SettleRefusal, ThreadEvent,
    ThreadState, UnsnoozeReason, UsageLimit, activity_anchor, apply_all, auto_settlement_enabled,
    can_snooze, effective_snoozed, has_queued_turn_start, inactivity_anchor, is_actionable,
    is_auto_settlement_candidate, is_snoozed, is_unread, is_valid_order_key, is_working,
    is_working_with_background, needs_attention, needs_close_confirmation, pull_request_outcome,
    pull_request_settles, raised_hand_while_snoozed, resolve_auto_settlement_at, section,
    settle_refusal, tab_for, woke_at, working_with_grace,
};
pub use store::{
    EventStore, InMemoryEventStore, JOURNAL_SIZE_LIMIT_BYTES, SqliteEventStore, StoreError,
    StoreSpace, StoredEvent, WAL_STORE_PRAGMAS, optimize_sqlite, optimize_sqlite_on_open,
    read_pragma, wal_store_options,
};
