//! Lifecycle tests: T3 Code's cases ported to the daemon's pure functions,
//! the legacy replay mapping, and clock-skew sweeps.

use super::*;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
}

fn ms(millis: i64) -> DateTime<Utc> {
    at(0) + Duration::milliseconds(millis)
}

const DAY: i64 = 24 * 3600;

fn settings() -> LifecycleSettings {
    LifecycleSettings::default()
}

fn auto(days: Option<u8>) -> ThreadLifecycleSettings {
    ThreadLifecycleSettings {
        auto_settle_after_days: days,
        ..ThreadLifecycleSettings::default()
    }
}

fn state_after(events: &[ThreadEvent]) -> ThreadState {
    apply_all(ThreadState::new(at(0)), events)
}

fn sent(at_s: i64) -> Vec<ThreadEvent> {
    vec![
        ThreadEvent::MessageReceived {
            source: MessageSource::User,
            at: at(at_s),
        },
        ThreadEvent::TurnQueued { at: at(at_s) },
        ThreadEvent::TurnStarted { at: at(at_s) },
    ]
}

fn finished(start: i64, end: i64) -> Vec<ThreadEvent> {
    let mut events = sent(start);
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Completed,
        at: at(end),
    });
    events
}

fn section_at(state: &ThreadState, now: DateTime<Utc>) -> ThreadSection {
    section(state, now, &settings())
}

// ---- Working ---------------------------------------------------------------

#[test]
fn a_new_thread_is_active_not_working() {
    let state = ThreadState::new(at(0));
    assert!(!is_working(&state));
    assert_eq!(section_at(&state, at(0)), ThreadSection::Active);
    assert_eq!(tab_for(&state, at(0), &settings()), ThreadTab::Done);
    assert!(!is_unread(&state));
}

#[test]
fn queued_and_running_turns_are_working() {
    let queued = state_after(&[ThreadEvent::TurnQueued { at: at(1) }]);
    assert!(is_working(&queued));
    let running = queued.apply(&ThreadEvent::TurnStarted { at: at(2) });
    assert!(is_working(&running));
    assert_eq!(section_at(&running, at(2)), ThreadSection::Working);
    assert_eq!(tab_for(&running, at(2), &settings()), ThreadTab::Working);
    assert_eq!(running.turn_count, 1);
}

#[test]
fn raised_hands_are_not_working() {
    for event in [
        ThreadEvent::ApprovalRequested { at: at(2) },
        ThreadEvent::QuestionAsked {
            at: at(2),
            first_asked_at: None,
        },
        ThreadEvent::GuestRequestAdded {
            request_id: "greq_1".into(),
            at: at(2),
        },
    ] {
        let mut events = sent(1);
        events.push(event.clone());
        let state = state_after(&events);
        assert!(!is_working(&state), "{event:?}");
        assert!(is_actionable(&state), "{event:?}");
        assert_eq!(
            section_at(&state, at(2)),
            ThreadSection::Active,
            "{event:?}"
        );
    }
}

#[test]
fn a_rate_limited_thread_is_not_working_even_with_auto_resume() {
    for auto_resume in [true, false] {
        let mut events = sent(1);
        events.push(ThreadEvent::UsageLimitHit {
            reset_at: Some(at(100)),
            auto_resume,
            at: at(2),
        });
        let state = state_after(&events);
        assert!(!is_working(&state), "auto_resume {auto_resume}");
        assert_eq!(is_actionable(&state), !auto_resume);
    }
}

#[test]
fn a_watched_pull_request_keeps_a_finished_thread_working() {
    let mut state = state_after(&finished(1, 2));
    assert!(!is_working(&state));
    // The daemon's watch registry says a pull request is watched for it.
    assert!(state.set_background_work(true, at(3)));
    assert!(is_working(&state));
    assert_eq!(section_at(&state, at(600)), ThreadSection::Working);
    assert_eq!(tab_for(&state, at(600), &settings()), ThreadTab::Working);
    assert!(!state.set_background_work(true, at(4)), "no change");

    // The watch ends: the thread returns, with the exit grace.
    assert!(state.set_background_work(false, at(700)));
    assert!(!is_working(&state));
    assert_eq!(state.returned_at, Some(at(700)));
    // The run completed long ago, so the stale bypass skips the grace.
    assert_eq!(section_at(&state, at(700)), ThreadSection::Active);
}

#[test]
fn a_working_subagent_child_keeps_its_parent_working() {
    // A parent that finished its own turn while its child still runs.
    let mut parent = state_after(&finished(1, 2));
    assert!(parent.set_background_work(true, at(2)));
    assert!(working_with_grace(&parent, at(2), &settings()));
    // The parent's own events do not drop the live fact.
    let parent = parent.apply(&ThreadEvent::Visited { at: at(3) });
    assert!(is_working(&parent));
    // A raised hand still wins: the parent asks the person.
    let asking = parent.clone().apply(&ThreadEvent::QuestionAsked {
        at: at(4),
        first_asked_at: None,
    });
    assert!(!is_working(&asking));
    // Background work holds the thread out of auto-settle.
    assert!(!is_auto_settlement_candidate(
        &parent,
        LinkFacts::default(),
        at(30 * DAY)
    ));
}

#[test]
fn background_work_does_not_hold_a_failed_or_limited_thread() {
    let mut events = sent(1);
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Failed,
        at: at(2),
    });
    let mut failed = state_after(&events);
    failed.set_background_work(true, at(3));
    assert!(!is_working(&failed), "T3 shows a failed run, not idle work");

    let mut limited = state_after(&sent(1)).apply(&ThreadEvent::UsageLimitHit {
        reset_at: Some(at(600)),
        auto_resume: true,
        at: at(2),
    });
    limited.set_background_work(true, at(3));
    assert!(!is_working(&limited));
}

#[test]
fn background_work_does_not_hide_a_limit_failure() {
    for status in [TurnStatus::TokenLimit, TurnStatus::TurnLimit] {
        let mut events = sent(1);
        events.push(ThreadEvent::TurnCompleted { status, at: at(2) });
        let ended = state_after(&events);
        assert!(ended.pending_failure, "{status:?} is a failure to see");

        // A watched pull request on the thread itself.
        let mut watched = ended.clone();
        watched.set_background_work(true, at(3));
        assert!(!is_working(&watched), "watch, {status:?}");
        assert!(is_actionable(&watched), "watch, {status:?}");
        assert_ne!(section_at(&watched, at(600)), ThreadSection::Working);

        // A parent whose own run hit the limit while a subagent child works:
        // the daemon hands it the same background fact.
        let mut parent = ended.clone();
        parent.set_background_work(true, at(3));
        assert!(
            !is_working_with_background(&parent, true),
            "subagent, {status:?}"
        );
        assert!(!working_with_grace(&parent, at(600), &settings()));

        // Once the failure is seen, the background work holds the thread
        // again, as T3 shows Waiting after the failure was looked at.
        let seen = parent.apply(&ThreadEvent::Acknowledge { at: at(4) });
        assert!(!seen.pending_failure);
        assert!(is_working(&seen), "seen, {status:?}");
    }
    // A failure raised outside a turn outcome counts the same way.
    let mut raised = state_after(&finished(1, 2)).apply(&ThreadEvent::FailureRaised { at: at(3) });
    raised.set_background_work(true, at(4));
    assert!(!is_working(&raised));
}

#[test]
fn the_exit_grace_holds_working_for_two_seconds() {
    let state = state_after(&finished(1, 10));
    assert_eq!(state.returned_at, Some(at(10)));
    assert!(working_with_grace(&state, at(10), &settings()));
    assert!(working_with_grace(&state, ms(11_999), &settings()));
    assert!(!working_with_grace(&state, at(12), &settings()));
    assert_eq!(section_at(&state, at(11)), ThreadSection::Working);
    assert_eq!(section_at(&state, at(13)), ThreadSection::Active);
    assert_eq!(tab_for(&state, at(13), &settings()), ThreadTab::Done);
}

#[test]
fn the_grace_is_suppressed_when_actionable_placed_or_excluded() {
    let base = finished(1, 10);
    let suppressors: Vec<ThreadEvent> = vec![
        ThreadEvent::FailureRaised { at: at(10) },
        ThreadEvent::GuestRequestAdded {
            request_id: "greq_1".into(),
            at: at(10),
        },
        ThreadEvent::Pinned {
            order_key: None,
            at: at(10),
        },
        ThreadEvent::Settled {
            settled_at: at(10),
            auto: false,
            migrated: false,
            at: at(10),
        },
        ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(10),
        },
        ThreadEvent::ActiveReordered {
            order_key: "m".into(),
            at: at(10),
        },
    ];
    for suppressor in suppressors {
        let mut events = base.clone();
        events.push(suppressor.clone());
        let state = state_after(&events);
        assert!(
            !working_with_grace(&state, ms(10_500), &settings()),
            "{suppressor:?} must end the grace"
        );
    }
}

#[test]
fn a_limit_pause_gets_no_grace() {
    let mut events = sent(1);
    events.push(ThreadEvent::UsageLimitHit {
        reset_at: Some(at(100)),
        auto_resume: true,
        at: at(10),
    });
    let state = state_after(&events);
    assert_eq!(state.returned_at, Some(at(10)));
    assert!(!working_with_grace(&state, ms(10_500), &settings()));
}

#[test]
fn a_visit_is_not_activity() {
    let state = state_after(&finished(1, 2)).apply(&ThreadEvent::Visited { at: at(50) });
    assert_eq!(state.last_activity, at(2));
    assert_eq!(state.last_event_at, at(50));
}

#[test]
fn a_failed_turn_gets_no_grace() {
    let mut events = sent(1);
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Failed,
        at: at(10),
    });
    let state = state_after(&events);
    assert!(!working_with_grace(&state, ms(10_500), &settings()));
    assert!(needs_attention(&state, ms(10_500), &settings()));
}

#[test]
fn the_stale_bypass_is_measured_from_run_completion() {
    let tuned = settings()
        .with_working_exit_grace(Duration::seconds(120))
        .with_stale_bypass(Duration::seconds(60));
    let state = state_after(&finished(1, 10));
    assert!(working_with_grace(&state, at(69), &tuned));
    assert!(
        !working_with_grace(&state, at(70), &tuned),
        "a run that completed 60 s ago gets no grace"
    );
}

#[test]
fn clock_skew_never_flickers_a_returned_thread_out_of_working() {
    let state = state_after(&finished(1, 10));
    // A clock anywhere behind the return reads as zero elapsed.
    for behind in 0..=600 {
        let now = at(10) - Duration::milliseconds(behind * 100);
        assert!(
            working_with_grace(&state, now, &settings()),
            "{behind}00 ms behind must stay Working"
        );
        assert_eq!(section_at(&state, now), ThreadSection::Working);
    }
    // And a clock ahead never shows a grace longer than configured.
    for ahead in 0..=600 {
        let now = at(10) + Duration::milliseconds(ahead * 100);
        let expected = Duration::milliseconds(ahead * 100) < DEFAULT_WORKING_EXIT_GRACE;
        assert_eq!(working_with_grace(&state, now, &settings()), expected);
    }
}

#[test]
fn clock_skew_never_hides_a_snooze_early_or_holds_it_late() {
    let state = ThreadState::new(at(0)).apply(&ThreadEvent::Snooze {
        until: Some(at(100)),
        at: at(1),
    });
    for offset in -100..=100 {
        let now = at(100) + Duration::seconds(offset);
        assert_eq!(
            effective_snoozed(&state, now),
            offset < 0,
            "offset {offset}"
        );
    }
}

#[test]
fn returned_at_replays_to_the_same_value() {
    let events = finished(1, 10);
    let once = state_after(&events);
    let twice = state_after(&events);
    assert_eq!(once, twice);
    assert_eq!(once.returned_at, Some(at(10)));
}

// ---- Stored settlement ------------------------------------------------------

#[test]
fn settle_clears_pin_keys_and_snooze_and_the_next_message_unsettles() {
    let state = state_after(&[
        ThreadEvent::Pinned {
            order_key: Some("m".into()),
            at: at(1),
        },
        ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(2),
        },
        ThreadEvent::Settled {
            settled_at: at(3),
            auto: false,
            migrated: false,
            at: at(3),
        },
    ]);
    assert!(state.is_settled());
    assert_eq!(state.settled_at, Some(at(3)));
    assert_eq!(state.pinned_at, None);
    assert_eq!(state.pin_order_key, None);
    assert_eq!(state.active_order_key, None);
    assert_eq!(state.snoozed_until, None);
    assert_eq!(section_at(&state, at(4)), ThreadSection::Settled);
    assert_eq!(tab_for(&state, at(4), &settings()), ThreadTab::Settled);

    let woken = apply_all(state, &sent(10));
    assert_eq!(woken.settled_override, None);
    assert_eq!(woken.settled_at, None);
    assert_eq!(woken.unsettled_at, Some(at(10)));
}

#[test]
fn an_automatic_message_also_clears_the_override() {
    let state = state_after(&[ThreadEvent::Settled {
        settled_at: at(1),
        auto: true,
        migrated: false,
        at: at(1),
    }])
    .apply(&ThreadEvent::MessageReceived {
        source: MessageSource::Automatic,
        at: at(5),
    });
    assert_eq!(state.settled_override, None);
    assert_eq!(state.unsettled_at, Some(at(5)));
}

#[test]
fn unsettle_marks_active_and_can_restore_unsettled_at() {
    let settled = state_after(&[ThreadEvent::Settled {
        settled_at: at(1),
        auto: false,
        migrated: false,
        at: at(1),
    }]);
    let unsettled = settled.clone().apply(&ThreadEvent::Unsettled {
        restore: false,
        restore_unsettled_at: None,
        at: at(5),
    });
    assert_eq!(unsettled.settled_override, Some(SettledOverride::Active));
    assert_eq!(unsettled.unsettled_at, Some(at(5)));
    assert_eq!(unsettled.settled_at, None);

    let undone = settled.apply(&ThreadEvent::Unsettled {
        restore: true,
        restore_unsettled_at: None,
        at: at(5),
    });
    assert_eq!(undone.unsettled_at, None);
}

#[test]
fn placement_by_the_person_is_named_but_the_sweep_is_not() {
    let by_hand = state_after(&[ThreadEvent::Settled {
        settled_at: at(1),
        auto: false,
        migrated: false,
        at: at(1),
    }]);
    assert_eq!(by_hand.user_placed_at, Some(at(1)));
    let by_sweep = state_after(&[ThreadEvent::Settled {
        settled_at: at(1),
        auto: true,
        migrated: false,
        at: at(1),
    }]);
    assert_eq!(by_sweep.user_placed_at, None);
    assert_eq!(by_sweep.placement_changed_at, Some(at(1)));
}

// ---- Pins and order keys ----------------------------------------------------

#[test]
fn a_pin_is_durable_across_turns() {
    let mut events = vec![ThreadEvent::Pinned {
        order_key: Some("m".into()),
        at: at(1),
    }];
    events.extend(finished(2, 3));
    events.extend(finished(4, 5));
    let state = state_after(&events);
    assert_eq!(state.pinned_at, Some(at(1)));
    assert_eq!(state.pin_order_key.as_deref(), Some("m"));
    assert_eq!(section_at(&state, at(100)), ThreadSection::Pinned);
}

#[test]
fn pinning_keeps_pinned_at_promotes_settled_and_clears_snooze() {
    let state = state_after(&[
        ThreadEvent::Pinned {
            order_key: None,
            at: at(1),
        },
        ThreadEvent::Pinned {
            order_key: Some("c".into()),
            at: at(2),
        },
    ]);
    assert_eq!(
        state.pinned_at,
        Some(at(1)),
        "an existing pin keeps its time"
    );
    assert_eq!(
        state.pin_order_key, None,
        "a repeated pin never moves the thread; that is a pin reorder"
    );

    let settled = state_after(&[
        ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(1),
        },
        ThreadEvent::Settled {
            settled_at: at(2),
            auto: false,
            migrated: false,
            at: at(2),
        },
        ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(3),
        },
        ThreadEvent::Pinned {
            order_key: None,
            at: at(4),
        },
    ]);
    assert_eq!(settled.settled_override, Some(SettledOverride::Active));
    assert_eq!(settled.unsettled_at, Some(at(4)));
    assert_eq!(settled.snoozed_until, None);
    assert_eq!(section_at(&settled, at(5)), ThreadSection::Pinned);
}

#[test]
fn a_repeated_pin_keeps_the_original_order_key() {
    let state = state_after(&[
        ThreadEvent::Pinned {
            order_key: Some("m".into()),
            at: at(1),
        },
        ThreadEvent::Pinned {
            order_key: Some("c".into()),
            at: at(2),
        },
    ]);
    assert_eq!(state.pinned_at, Some(at(1)));
    assert_eq!(state.pin_order_key.as_deref(), Some("m"));

    // A durable pin on top of a pre-ADR-056 pin is the pin being created, so
    // it takes its key.
    let legacy = state_after(&[
        ThreadEvent::ManualMove {
            tab: ThreadTab::Working,
            pinned: true,
            at: at(1),
        },
        ThreadEvent::Pinned {
            order_key: Some("c".into()),
            at: at(2),
        },
    ]);
    assert!(!legacy.legacy_pin);
    assert_eq!(legacy.pin_order_key.as_deref(), Some("c"));
}

#[test]
fn pinning_a_snoozed_thread_stamps_the_wake() {
    let state = state_after(&[
        ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(1),
        },
        ThreadEvent::Pinned {
            order_key: None,
            at: at(4),
        },
    ]);
    assert_eq!(state.snoozed_until, None);
    assert_eq!(state.last_snooze_wake_at, Some(at(4)));

    // No snooze, no wake to stamp.
    let plain = state_after(&[ThreadEvent::Pinned {
        order_key: None,
        at: at(4),
    }]);
    assert_eq!(plain.last_snooze_wake_at, None);
}

#[test]
fn unpin_and_reorder_follow_t3() {
    let pinned = state_after(&[ThreadEvent::Pinned {
        order_key: Some("m".into()),
        at: at(1),
    }]);
    let reordered = pinned.clone().apply(&ThreadEvent::PinReordered {
        order_key: "f".into(),
        at: at(2),
    });
    assert_eq!(reordered.pin_order_key.as_deref(), Some("f"));
    let unpinned = reordered.apply(&ThreadEvent::Unpinned { at: at(3) });
    assert_eq!(unpinned.pinned_at, None);
    assert_eq!(unpinned.pin_order_key, None);

    // An active reorder of a pinned thread is ignored on replay; the daemon
    // refuses it before it is written.
    let ignored = pinned.apply(&ThreadEvent::ActiveReordered {
        order_key: "q".into(),
        at: at(4),
    });
    assert_eq!(ignored.active_order_key, None);

    let active = ThreadState::new(at(0)).apply(&ThreadEvent::ActiveReordered {
        order_key: "q".into(),
        at: at(1),
    });
    assert_eq!(active.active_order_key.as_deref(), Some("q"));
    // Pinning and snoozing keep the active key; settling clears it.
    let kept = active
        .clone()
        .apply(&ThreadEvent::Pinned {
            order_key: None,
            at: at(2),
        })
        .apply(&ThreadEvent::Snooze {
            until: Some(at(500)),
            at: at(3),
        });
    assert_eq!(kept.active_order_key.as_deref(), Some("q"));
    let settled = active.apply(&ThreadEvent::Settled {
        settled_at: at(4),
        auto: false,
        migrated: false,
        at: at(4),
    });
    assert_eq!(settled.active_order_key, None);
}

#[test]
fn order_keys_are_validated_like_t3() {
    for valid in ["b", "m", "zz", "abc"] {
        assert!(is_valid_order_key(valid), "{valid}");
    }
    for invalid in [
        "",
        "a",
        "ba",
        "B",
        "m1",
        "m-",
        &"m".repeat(MAX_ORDER_KEY_LEN + 1),
    ] {
        assert!(!is_valid_order_key(invalid), "{invalid}");
    }
}

// ---- Snooze -----------------------------------------------------------------

fn snoozed() -> ThreadState {
    ThreadState::new(at(0)).apply(&ThreadEvent::Snooze {
        until: Some(at(1000)),
        at: at(10),
    })
}

#[test]
fn snooze_hides_until_its_time_and_expiry_needs_no_event() {
    let state = snoozed();
    assert!(effective_snoozed(&state, at(500)));
    assert_eq!(section_at(&state, at(500)), ThreadSection::Snoozed);
    assert!(!effective_snoozed(&state, at(1000)));
    assert_eq!(section_at(&state, at(1001)), ThreadSection::Active);
}

#[test]
fn a_raised_hand_shows_the_thread_but_keeps_the_stored_snooze() {
    let raised = snoozed().apply(&ThreadEvent::ApprovalRequested { at: at(20) });
    assert!(!effective_snoozed(&raised, at(30)));
    assert_eq!(
        raised.snoozed_until,
        Some(at(1000)),
        "the snooze stays stored"
    );

    let answered = raised.apply(&ThreadEvent::ApprovalResolved { at: at(40) });
    assert!(
        effective_snoozed(&answered, at(50)),
        "once the hand is dealt with the thread is snoozed again"
    );
}

#[test]
fn only_a_new_question_wakes_a_snooze() {
    let asked_before = ThreadState::new(at(0))
        .apply(&ThreadEvent::QuestionAsked {
            at: at(5),
            first_asked_at: None,
        })
        .apply(&ThreadEvent::Snooze {
            until: Some(at(1000)),
            at: at(10),
        });
    assert!(
        effective_snoozed(&asked_before, at(20)),
        "snoozing an open question means ask me later"
    );
    let asked_after = snoozed().apply(&ThreadEvent::QuestionAsked {
        at: at(20),
        first_asked_at: None,
    });
    assert!(!effective_snoozed(&asked_after, at(30)));
}

#[test]
fn only_a_failure_newer_than_the_snooze_wakes_it() {
    let mut events = finished(1, 5);
    events[3] = ThreadEvent::TurnCompleted {
        status: TurnStatus::Failed,
        at: at(5),
    };
    events.push(ThreadEvent::Snooze {
        until: Some(at(1000)),
        at: at(10),
    });
    let old_failure = state_after(&events);
    assert!(effective_snoozed(&old_failure, at(20)));
    let new_failure = old_failure.apply(&ThreadEvent::FailureRaised { at: at(20) });
    assert!(!effective_snoozed(&new_failure, at(30)));
}

#[test]
fn a_guest_message_wakes_and_a_run_completion_does_not() {
    let guest = snoozed().apply(&ThreadEvent::GuestRequestAdded {
        request_id: "greq_1".into(),
        at: at(20),
    });
    assert!(!effective_snoozed(&guest, at(30)));

    let mut events = sent(1);
    events.push(ThreadEvent::Snooze {
        until: Some(at(1000)),
        at: at(2),
    });
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Completed,
        at: at(3),
    });
    assert!(effective_snoozed(&state_after(&events), at(4)));
}

#[test]
fn only_a_user_message_or_an_answer_unsnoozes() {
    let automatic = snoozed().apply(&ThreadEvent::MessageReceived {
        source: MessageSource::Automatic,
        at: at(20),
    });
    assert!(effective_snoozed(&automatic, at(30)));
    assert_eq!(automatic.last_snooze_wake_at, None);

    let user = snoozed().apply(&ThreadEvent::MessageReceived {
        source: MessageSource::User,
        at: at(20),
    });
    assert!(!effective_snoozed(&user, at(30)));
    assert_eq!(user.snoozed_until, None);
    assert_eq!(user.last_snooze_wake_at, Some(at(20)));

    let answered = snoozed()
        .apply(&ThreadEvent::QuestionAsked {
            at: at(20),
            first_asked_at: None,
        })
        .apply(&ThreadEvent::QuestionAnswered {
            at: at(30),
            automatic: false,
        });
    assert_eq!(answered.snoozed_until, None);
    assert_eq!(answered.last_snooze_wake_at, Some(at(30)));
}

#[test]
fn wake_snooze_none_and_unsnoozed_all_end_it() {
    for event in [
        ThreadEvent::Wake { at: at(20) },
        ThreadEvent::Snooze {
            until: None,
            at: at(20),
        },
        ThreadEvent::Unsnoozed {
            reason: UnsnoozeReason::User,
            at: at(20),
        },
    ] {
        let woken = snoozed().apply(&event);
        assert!(!effective_snoozed(&woken, at(30)), "{event:?}");
        assert_eq!(woken.last_snooze_wake_at, Some(at(20)), "{event:?}");
    }
}

#[test]
fn can_snooze_refuses_approvals_guests_and_queued_starts() {
    assert!(can_snooze(&ThreadState::new(at(0)), at(1)));
    let approval = state_after(&[ThreadEvent::ApprovalRequested { at: at(1) }]);
    assert!(!can_snooze(&approval, at(2)));
    let guest = state_after(&[ThreadEvent::GuestRequestAdded {
        request_id: "greq_1".into(),
        at: at(1),
    }]);
    assert!(!can_snooze(&guest, at(2)));
    let queued = state_after(&[ThreadEvent::TurnQueued { at: at(1) }]);
    assert!(!can_snooze(&queued, at(2)));
    let question = state_after(&[ThreadEvent::QuestionAsked {
        at: at(1),
        first_asked_at: None,
    }]);
    assert!(can_snooze(&question, at(2)), "a question may wait");
    let running = state_after(&sent(1));
    assert!(
        can_snooze(&running, at(2)),
        "T3 lets a running thread snooze"
    );
}

#[test]
fn a_queued_turn_start_is_bounded_both_ways() {
    let message = state_after(&[ThreadEvent::MessageReceived {
        source: MessageSource::User,
        at: at(100),
    }]);
    assert!(has_queued_turn_start(&message, at(100)));
    assert!(has_queued_turn_start(&message, at(100 + 120)));
    assert!(!has_queued_turn_start(&message, at(100 + 121)));
    assert!(!has_queued_turn_start(&message, at(100 - 121)));
    let started = apply_all(message, &[ThreadEvent::TurnStarted { at: at(101) }]);
    assert!(!has_queued_turn_start(&started, at(102)));
}

// ---- Auto-settle ------------------------------------------------------------

#[test]
fn the_sweep_settles_after_n_days_backdated_to_the_anchor() {
    let state = state_after(&finished(10, 20));
    let links = LinkFacts::default();
    assert_eq!(
        resolve_auto_settlement_at(&state, links, at(20 + 7 * DAY), &auto(Some(7))),
        None,
        "exactly N days is not yet over"
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, links, at(21 + 7 * DAY), &auto(Some(7))),
        Some(at(20))
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, links, at(21 + DAY), &auto(Some(1))),
        Some(at(20))
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, links, at(1000 * DAY), &auto(None)),
        None,
        "Never never settles"
    );
}

#[test]
fn the_inactivity_anchor_ignores_placement_and_visits() {
    let mut events = finished(10, 20);
    events.push(ThreadEvent::Visited { at: at(500) });
    events.push(ThreadEvent::AutoSettleSet {
        enabled: true,
        at: at(600),
    });
    events.push(ThreadEvent::AgentStateChanged {
        state: AgentState::Idle,
        at: at(700),
    });
    let state = state_after(&events);
    assert_eq!(inactivity_anchor(&state, at(800)), at(20));
}

#[test]
fn the_anchor_is_floored_at_creation_and_moved_by_snooze_wakes() {
    let new = ThreadState::new(at(5));
    assert_eq!(inactivity_anchor(&new, at(10)), at(5));

    let early_wake = state_after(&finished(10, 20)).apply(&ThreadEvent::Snooze {
        until: Some(at(10_000)),
        at: at(30),
    });
    let woken = early_wake.clone().apply(&ThreadEvent::Wake { at: at(40) });
    assert_eq!(inactivity_anchor(&woken, at(50)), at(40));

    // A snooze timer that already passed counts as a wake at its time.
    assert_eq!(inactivity_anchor(&early_wake, at(20_000)), at(10_000));
    assert_eq!(inactivity_anchor(&early_wake, at(5_000)), at(20));
}

#[test]
fn candidates_follow_t3s_rules() {
    let idle = state_after(&finished(1, 2));
    let now = at(30 * DAY);
    let links = LinkFacts::default();
    assert!(is_auto_settlement_candidate(&idle, links, now));

    let blocked: Vec<(&str, ThreadState)> = vec![
        (
            "settled",
            idle.clone().apply(&ThreadEvent::Settled {
                settled_at: at(3),
                auto: false,
                migrated: false,
                at: at(3),
            }),
        ),
        (
            "explicitly active",
            idle.clone().apply(&ThreadEvent::Unsettled {
                restore: false,
                restore_unsettled_at: None,
                at: at(3),
            }),
        ),
        (
            "pinned",
            idle.clone().apply(&ThreadEvent::Pinned {
                order_key: None,
                at: at(3),
            }),
        ),
        (
            "never",
            idle.clone().apply(&ThreadEvent::AutoSettleSet {
                enabled: false,
                at: at(3),
            }),
        ),
        (
            "approval",
            idle.clone()
                .apply(&ThreadEvent::ApprovalRequested { at: at(3) }),
        ),
        (
            "question",
            idle.clone().apply(&ThreadEvent::QuestionAsked {
                at: at(3),
                first_asked_at: None,
            }),
        ),
        (
            "guest",
            idle.clone().apply(&ThreadEvent::GuestRequestAdded {
                request_id: "greq_1".into(),
                at: at(3),
            }),
        ),
        (
            "running",
            idle.clone().apply(&ThreadEvent::TurnStarted { at: at(3) }),
        ),
        (
            "rate limited",
            idle.clone().apply(&ThreadEvent::UsageLimitHit {
                reset_at: None,
                auto_resume: true,
                at: at(3),
            }),
        ),
        (
            "snoozed",
            idle.clone().apply(&ThreadEvent::Snooze {
                until: Some(at(40 * DAY)),
                at: at(3),
            }),
        ),
    ];
    for (name, state) in blocked {
        assert!(!is_auto_settlement_candidate(&state, links, now), "{name}");
        assert_eq!(
            resolve_auto_settlement_at(&state, links, now, &auto(Some(1))),
            None,
            "{name}"
        );
    }
    let watched = LinkFacts {
        has_link: true,
        watched: true,
        ..LinkFacts::default()
    };
    assert!(!is_auto_settlement_candidate(&idle, watched, now));

    // Only an armed auto-resume holds a limit pause. A limit with no reset
    // time, or one whose resume was cancelled, settles like any idle thread.
    let unarmed = state_after(&sent(1)).apply(&ThreadEvent::UsageLimitHit {
        reset_at: None,
        auto_resume: false,
        at: at(2),
    });
    assert!(is_auto_settlement_candidate(&unarmed, links, now));
    assert_eq!(
        resolve_auto_settlement_at(&unarmed, links, now, &auto(Some(7))),
        Some(at(1))
    );
    let cancelled = state_after(&sent(1))
        .apply(&ThreadEvent::UsageLimitHit {
            reset_at: Some(at(600)),
            auto_resume: true,
            at: at(2),
        })
        .apply(&ThreadEvent::LimitAutoResumeSet {
            auto_resume: false,
            at: at(3),
        });
    assert!(is_auto_settlement_candidate(&cancelled, links, now));
}

#[test]
fn keep_pull_requests_blocks_inactivity_settling_for_linked_threads() {
    let idle = state_after(&finished(1, 2));
    let now = at(30 * DAY);
    let linked = LinkFacts {
        has_link: true,
        watched: false,
        ..LinkFacts::default()
    };
    assert!(resolve_auto_settlement_at(&idle, linked, now, &auto(Some(7))).is_some());
    let keep = ThreadLifecycleSettings {
        keep_pull_requests: true,
        ..auto(Some(7))
    };
    assert_eq!(resolve_auto_settlement_at(&idle, linked, now, &keep), None);
    assert!(resolve_auto_settlement_at(&idle, LinkFacts::default(), now, &keep).is_some());
}

#[test]
fn a_failed_thread_still_settles_after_inactivity() {
    let mut events = sent(1);
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Failed,
        at: at(2),
    });
    let state = state_after(&events);
    assert_eq!(
        resolve_auto_settlement_at(&state, LinkFacts::default(), at(8 * DAY), &auto(Some(7))),
        Some(at(2))
    );
}

// ---- Unread -----------------------------------------------------------------

#[test]
fn unread_comes_from_visits() {
    let done = state_after(&finished(1, 2));
    assert!(is_unread(&done));
    assert!(needs_attention(&done, at(10), &settings()));
    let seen = done.apply(&ThreadEvent::Visited { at: at(3) });
    assert!(!is_unread(&seen));
    assert!(!needs_attention(&seen, at(10), &settings()));
    let again = apply_all(seen, &finished(4, 5));
    assert!(is_unread(&again));
}

#[test]
fn marking_unread_undoes_the_visit_and_is_no_activity() {
    let unread = ThreadEvent::MarkedUnread { at: at(20) };
    let seen = state_after(&finished(1, 2)).apply(&ThreadEvent::Visited { at: at(10) });
    let marked = seen.clone().apply(&unread);
    assert!(is_unread(&marked));
    assert!(needs_attention(&marked, at(30), &settings()));
    assert_eq!(marked.last_activity, seen.last_activity);
    assert_eq!(marked.placement_changed_at, seen.placement_changed_at);
    assert_eq!(
        marked.clone().apply(&unread).last_visited_at,
        marked.last_visited_at
    );
    assert!(!is_unread(
        &marked.apply(&ThreadEvent::Visited { at: at(21) })
    ));

    // Nothing finished, so nothing to have missed.
    let fresh = ThreadState::new(at(0)).apply(&ThreadEvent::Visited { at: at(1) });
    assert!(!is_unread(&fresh.apply(&unread)));
}

// ---- Archive ----------------------------------------------------------------

fn archived(state: ThreadState, at_s: i64) -> ThreadState {
    state.apply(&ThreadEvent::Archived { at: at(at_s) })
}

fn settled(at_s: i64) -> ThreadEvent {
    ThreadEvent::Settled {
        settled_at: at(at_s),
        auto: false,
        migrated: false,
        at: at(at_s),
    }
}

#[test]
fn settling_never_archives() {
    let state = state_after(&finished(1, 2)).apply(&settled(3));
    assert!(state.is_settled() && !state.is_archived());
    // Restoring a thread that is only settled changes nothing.
    let restored = state.clone().apply(&ThreadEvent::Unarchived { at: at(4) });
    assert!(restored.is_settled());
    assert_eq!(restored.settled_at, state.settled_at);
}

#[test]
fn an_archived_thread_returns_to_where_it_was() {
    let pinned = state_after(&finished(1, 2)).apply(&ThreadEvent::Pinned {
        order_key: Some("m".into()),
        at: at(3),
    });
    let active = archived(pinned, 4);
    assert!(active.is_archived() && active.is_settled() && !active.pinned());
    assert_eq!(active.last_activity, at(2), "archiving is no activity");
    let restored = active.apply(&ThreadEvent::Unarchived { at: at(5) });
    assert!(!restored.is_archived());
    assert_eq!(section_at(&restored, at(100)), ThreadSection::Active);
    assert_eq!(
        restored.settled_override,
        Some(SettledOverride::Active),
        "the sweep leaves a restored thread alone"
    );

    let was_settled = archived(state_after(&finished(1, 2)).apply(&settled(3)), 4);
    assert_eq!(was_settled.settled_at, Some(at(3)));
    // A repeat keeps the first time and where the thread came from.
    let was_settled = archived(was_settled, 5);
    assert_eq!(was_settled.archived_at, Some(at(4)));
    let restored = was_settled.apply(&ThreadEvent::Unarchived { at: at(6) });
    assert!(!restored.is_archived());
    assert_eq!(section_at(&restored, at(100)), ThreadSection::Settled);
    assert_eq!(restored.settled_at, Some(at(3)));
}

#[test]
fn work_or_a_pin_takes_a_thread_out_of_the_archive() {
    let put_away = archived(state_after(&finished(1, 2)), 3);
    for event in [
        ThreadEvent::MessageReceived {
            source: MessageSource::User,
            at: at(4),
        },
        ThreadEvent::TurnStarted { at: at(4) },
        ThreadEvent::Pinned {
            order_key: None,
            at: at(4),
        },
        ThreadEvent::Unsettled {
            restore: false,
            restore_unsettled_at: None,
            at: at(4),
        },
    ] {
        let state = put_away.clone().apply(&event);
        assert!(!state.is_archived() && !state.is_settled(), "{event:?}");
        // Settling it later is only a settle.
        assert!(!state.apply(&settled(5)).is_archived(), "{event:?}");
    }
    let visited = put_away.apply(&ThreadEvent::Visited { at: at(4) });
    assert!(visited.is_archived(), "reading it leaves it archived");
}

#[test]
fn a_raised_hand_takes_a_thread_out_of_the_archive() {
    for event in [
        ThreadEvent::ApprovalRequested { at: at(5) },
        ThreadEvent::QuestionAsked {
            at: at(5),
            first_asked_at: None,
        },
    ] {
        let active = archived(state_after(&finished(1, 2)), 3).apply(&event);
        assert!(!active.is_archived() && !active.is_settled(), "{event:?}");
        assert!(needs_attention(&active, at(6), &settings()));
        // One archived out of Settled goes back there, as a hand leaves it.
        let was_settled = state_after(&finished(1, 2)).apply(&settled(3));
        let was_settled = archived(was_settled, 4).apply(&event);
        assert!(!was_settled.is_archived() && was_settled.is_settled());
        assert!(needs_attention(&was_settled, at(6), &settings()));
    }
}

#[test]
fn an_archived_failure_asks_for_nothing() {
    let failed = state_after(&finished(1, 2)).apply(&ThreadEvent::FailureRaised { at: at(3) });
    assert!(needs_attention(&failed, at(10), &settings()));
    assert!(!needs_attention(&archived(failed, 4), at(10), &settings()));
}

#[test]
fn archive_events_keep_their_stored_form() {
    for (event, json) in [
        (
            ThreadEvent::Archived { at: at(0) },
            r#"{"type":"archived","at":"2023-11-14T22:13:20Z"}"#,
        ),
        (
            ThreadEvent::Unarchived { at: at(0) },
            r#"{"type":"unarchived","at":"2023-11-14T22:13:20Z"}"#,
        ),
        (
            ThreadEvent::MarkedUnread { at: at(0) },
            r#"{"type":"marked_unread","at":"2023-11-14T22:13:20Z"}"#,
        ),
    ] {
        assert_eq!(serde_json::to_string(&event).unwrap(), json);
        assert_eq!(old_row(json), event);
    }
}

#[test]
fn a_snooze_wakes_at_its_time_or_at_the_hand_that_raised_it() {
    let snoozed = state_after(&[ThreadEvent::Snooze {
        until: Some(at(100)),
        at: at(10),
    }]);
    assert_eq!(woke_at(&snoozed, at(50)), None, "still asleep");
    assert_eq!(woke_at(&snoozed, at(100)), Some(at(100)));
    assert_eq!(woke_at(&snoozed, at(500)), Some(at(100)));

    let mut failed = snoozed.clone();
    failed.pending_failure = true;
    failed.failure_at = Some(at(40));
    assert_eq!(
        woke_at(&failed, at(50)),
        Some(at(40)),
        "woken early by the failure"
    );

    let mut asked = snoozed.clone();
    asked.pending_question = true;
    asked.question_asked_at = Some(at(45));
    asked.pending_failure = true;
    asked.failure_at = Some(at(40));
    assert_eq!(woke_at(&asked, at(50)), Some(at(45)), "the later hand");

    let woken = snoozed.apply(&ThreadEvent::Wake { at: at(60) });
    assert_eq!(
        woke_at(&woken, at(500)),
        None,
        "an explicit wake leaves no snooze"
    );
}

// ---- Legacy replay ----------------------------------------------------------

#[test]
fn legacy_manual_moves_replay_as_adr_056_records() {
    let settled = state_after(&[ThreadEvent::ManualMove {
        tab: ThreadTab::Settled,
        pinned: false,
        at: at(5),
    }]);
    assert!(settled.is_settled());
    assert_eq!(settled.settled_at, Some(at(5)));
    assert_eq!(settled.last_visited_at, Some(at(5)));

    let reopened = settled.clone().apply(&ThreadEvent::ManualMove {
        tab: ThreadTab::Done,
        pinned: false,
        at: at(6),
    });
    assert_eq!(reopened.settled_override, Some(SettledOverride::Active));
    let untouched = ThreadState::new(at(0)).apply(&ThreadEvent::ManualMove {
        tab: ThreadTab::Done,
        pinned: false,
        at: at(6),
    });
    assert_eq!(untouched.settled_override, None);

    let pinned = ThreadState::new(at(0)).apply(&ThreadEvent::ManualMove {
        tab: ThreadTab::Working,
        pinned: true,
        at: at(7),
    });
    assert!(pinned.pinned() && pinned.legacy_pin);
    let started = pinned.apply(&ThreadEvent::TurnStarted { at: at(8) });
    assert!(!started.pinned(), "a legacy pin ends at the next turn");

    let durable = ThreadState::new(at(0))
        .apply(&ThreadEvent::ManualMove {
            tab: ThreadTab::Working,
            pinned: true,
            at: at(7),
        })
        .apply(&ThreadEvent::Pinned {
            order_key: None,
            at: at(8),
        })
        .apply(&ThreadEvent::TurnStarted { at: at(9) });
    assert_eq!(
        durable.pinned_at,
        Some(at(7)),
        "the migration's pin is durable"
    );

    let acknowledged = state_after(&finished(1, 2)).apply(&ThreadEvent::Acknowledge { at: at(3) });
    assert_eq!(acknowledged.last_visited_at, Some(at(3)));
    assert!(!acknowledged.is_settled());

    let reopen = settled.apply(&ThreadEvent::Reopen { at: at(9) });
    assert_eq!(reopen.settled_override, Some(SettledOverride::Active));

    let mut events = finished(1, 2);
    events.extend([
        ThreadEvent::BranchMerged { at: at(3) },
        ThreadEvent::PrClosed { at: at(4) },
        ThreadEvent::PrWatchStarted { at: at(5) },
        ThreadEvent::PrWatchStopped { at: at(6) },
    ]);
    let ignored = state_after(&events);
    assert_eq!(ignored.settled_override, None);
    assert_eq!(ignored.last_activity, at(2));
}

/// Parses one journal row exactly as a pre-ADR-056 daemon wrote it.
fn old_row(json: &str) -> ThreadEvent {
    serde_json::from_str(json).unwrap_or_else(|error| panic!("{json}: {error}"))
}

#[test]
fn literal_pre_adr_056_journal_rows_replay_with_their_new_meaning() {
    // A thread written by the old daemon: a typed message, a finished turn,
    // then the person's placements, all as the JSON the journal holds.
    let base = [
        r#"{"type":"message_received","source":"user","at":"2023-11-14T22:13:21Z"}"#,
        r#"{"type":"turn_queued","at":"2023-11-14T22:13:21Z"}"#,
        r#"{"type":"turn_started","at":"2023-11-14T22:13:21Z"}"#,
        r#"{"type":"turn_completed","status":"completed","at":"2023-11-14T22:13:22Z"}"#,
    ];
    let replay = |extra: &[&str]| {
        let events: Vec<ThreadEvent> = base.iter().chain(extra).map(|row| old_row(row)).collect();
        state_after(&events)
    };
    let done = replay(&[]);
    assert_eq!(done.last_turn_completed_at, Some(at(2)));
    assert!(is_unread(&done));

    let settled = replay(&[
        r#"{"type":"manual_move","tab":"settled","pinned":false,"at":"2023-11-14T22:13:25Z"}"#,
    ]);
    assert!(settled.is_settled());
    assert_eq!(settled.settled_at, Some(at(5)));
    assert_eq!(settled.last_visited_at, Some(at(5)), "and visited");
    assert_eq!(section_at(&settled, at(10)), ThreadSection::Settled);

    let acknowledged = replay(&[r#"{"type":"acknowledge","at":"2023-11-14T22:13:23Z"}"#]);
    assert_eq!(acknowledged.last_visited_at, Some(at(3)));
    assert!(!is_unread(&acknowledged));
    assert_eq!(acknowledged.settled_override, None);

    let reopened = replay(&[
        r#"{"type":"manual_move","tab":"settled","pinned":false,"at":"2023-11-14T22:13:25Z"}"#,
        r#"{"type":"reopen","at":"2023-11-14T22:13:26Z"}"#,
    ]);
    assert_eq!(reopened.settled_override, Some(SettledOverride::Active));
    assert_eq!(reopened.unsettled_at, Some(at(6)));
    assert_eq!(section_at(&reopened, at(10)), ThreadSection::Active);

    let pinned = replay(&[
        r#"{"type":"manual_move","tab":"working","pinned":true,"at":"2023-11-14T22:13:27Z"}"#,
    ]);
    assert_eq!(pinned.pinned_at, Some(at(7)));
    assert!(
        pinned.legacy_pin,
        "temporary until the migration or the next turn"
    );
    assert_eq!(section_at(&pinned, at(10)), ThreadSection::Pinned);
    let next_turn = pinned.apply(&old_row(
        r#"{"type":"turn_started","at":"2023-11-14T22:13:28Z"}"#,
    ));
    assert!(!next_turn.pinned());

    let back_to_done = replay(&[
        r#"{"type":"manual_move","tab":"settled","pinned":false,"at":"2023-11-14T22:13:25Z"}"#,
        r#"{"type":"manual_move","tab":"done","pinned":false,"at":"2023-11-14T22:13:26Z"}"#,
    ]);
    assert_eq!(back_to_done.settled_override, Some(SettledOverride::Active));
}

#[test]
fn every_event_round_trips_through_json() {
    let events = vec![
        ThreadEvent::Settled {
            settled_at: at(1),
            auto: true,
            migrated: true,
            at: at(2),
        },
        ThreadEvent::Unsettled {
            restore: true,
            restore_unsettled_at: Some(at(1)),
            at: at(2),
        },
        ThreadEvent::Pinned {
            order_key: Some("m".into()),
            at: at(2),
        },
        ThreadEvent::Unpinned { at: at(2) },
        ThreadEvent::PinReordered {
            order_key: "m".into(),
            at: at(2),
        },
        ThreadEvent::ActiveReordered {
            order_key: "m".into(),
            at: at(2),
        },
        ThreadEvent::AutoSettleSet {
            enabled: false,
            at: at(2),
        },
        ThreadEvent::Unsnoozed {
            reason: UnsnoozeReason::User,
            at: at(2),
        },
        ThreadEvent::Visited { at: at(2) },
        ThreadEvent::MessageReceived {
            source: MessageSource::Automatic,
            at: at(2),
        },
    ];
    for event in events {
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<ThreadEvent>(&json).unwrap(), event);
    }
    // A minimal settled event written by hand still decodes.
    let minimal: ThreadEvent = serde_json::from_str(
        r#"{"type":"settled","settled_at":"2023-11-14T22:13:21Z","at":"2023-11-14T22:13:21Z"}"#,
    )
    .unwrap();
    assert!(matches!(
        minimal,
        ThreadEvent::Settled {
            auto: false,
            migrated: false,
            ..
        }
    ));
}

// ---- Carried over from ADR-004 ---------------------------------------------

#[test]
fn a_rewind_finishes_the_thread() {
    let state = state_after(&[
        ThreadEvent::TurnStarted { at: at(1) },
        ThreadEvent::TurnCompleted {
            status: TurnStatus::Completed,
            at: at(2),
        },
        ThreadEvent::Rewound {
            removed_turns: 1,
            at: at(3),
        },
    ]);
    assert_eq!(state.turn_count, 0);
    assert_eq!(state.agent_state, AgentState::Done);
    assert!(!state.pending_failure);
    assert_eq!(section_at(&state, at(10)), ThreadSection::Active);
}

#[test]
fn limits_and_auto_resume_keep_their_agent_states() {
    let armed = ThreadState::new(at(0)).apply(&ThreadEvent::UsageLimitHit {
        reset_at: Some(at(100)),
        auto_resume: true,
        at: at(1),
    });
    assert_eq!(armed.agent_state, AgentState::Scheduled);
    assert!(!needs_attention(&armed, at(2), &settings()));
    let cancelled = armed.apply(&ThreadEvent::LimitAutoResumeSet {
        auto_resume: false,
        at: at(2),
    });
    assert_eq!(cancelled.agent_state, AgentState::RateLimited);
    assert!(needs_attention(&cancelled, at(3), &settings()));

    let parked = state_after(&[
        ThreadEvent::TurnStarted { at: at(1) },
        ThreadEvent::UsageLimitHit {
            reset_at: Some(at(100)),
            auto_resume: true,
            at: at(2),
        },
    ]);
    let released = parked.apply(&ThreadEvent::LimitResumeReleased { at: at(3) });
    assert_eq!(released.phase, Phase::Running);
    assert_eq!(released.turn_count, 1);
    assert!(is_working(&released));
}

#[test]
fn host_loss_raises_a_hand_and_restore_puts_it_down() {
    let lost =
        apply_all(ThreadState::new(at(0)), &sent(1)).apply(&ThreadEvent::HostLost { at: at(3) });
    assert_eq!(lost.agent_state, AgentState::Unreachable);
    assert!(needs_attention(&lost, at(4), &settings()));
    let restored = lost.apply(&ThreadEvent::HostRestored { at: at(5) });
    assert_eq!(restored.agent_state, AgentState::Thinking);
    assert!(is_working(&restored));
}

#[test]
fn settle_refusals_name_the_reason() {
    assert_eq!(settle_refusal(&ThreadState::new(at(0))), None);
    assert_eq!(
        settle_refusal(&state_after(&sent(1))),
        Some(SettleRefusal::Running)
    );
    assert_eq!(
        settle_refusal(&state_after(&[ThreadEvent::ApprovalRequested {
            at: at(1)
        }])),
        Some(SettleRefusal::ApprovalPending)
    );
    assert_eq!(
        settle_refusal(&state_after(&[ThreadEvent::QuestionAsked {
            at: at(1),
            first_asked_at: None
        }])),
        Some(SettleRefusal::QuestionPending)
    );
    assert_eq!(settle_refusal(&state_after(&finished(1, 2))), None);
}

#[test]
fn guest_requests_count_by_id() {
    let two = state_after(&[
        ThreadEvent::GuestRequestAdded {
            request_id: "greq_1".into(),
            at: at(1),
        },
        ThreadEvent::GuestRequestAdded {
            request_id: "greq_2".into(),
            at: at(2),
        },
        ThreadEvent::GuestRequestRemoved {
            request_id: "greq_1".into(),
            at: at(3),
        },
        ThreadEvent::GuestRequestRemoved {
            request_id: "greq_1".into(),
            at: at(4),
        },
    ]);
    assert_eq!(two.pending_guest_requests, 1);
    assert!(two.guest_requests.contains("greq_2"));
}

// ---- Settling from pull requests (T3's `resolveAutoSettlementAt`) ----------

fn merged(at_s: i64) -> PullRequestLinkState {
    PullRequestLinkState::Merged { at: Some(at(at_s)) }
}

fn closed(at_s: i64, checked_s: i64) -> PullRequestLinkState {
    PullRequestLinkState::Closed {
        at: Some(at(at_s)),
        checked_at: at(checked_s),
    }
}

fn link(linked_s: i64, state: PullRequestLinkState) -> PullRequestLinkFact {
    PullRequestLinkFact {
        linked_at: at(linked_s),
        state,
    }
}

fn pr_facts(links: &[PullRequestLinkFact]) -> LinkFacts {
    LinkFacts {
        has_link: !links.is_empty(),
        watched: false,
        pull_request: pull_request_outcome(links),
    }
}

/// A thread the person wrote in at 10 s whose turn finished at 20 s.
fn quiet_thread() -> ThreadState {
    state_after(&finished(10, 20))
}

#[test]
fn a_merge_after_the_last_user_message_settles_at_the_last_activity() {
    let state = quiet_thread();
    let facts = pr_facts(&[link(5, merged(100))]);
    // Long before the inactivity days, settled_at is the last activity.
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        Some(at(20))
    );
    // A merge exactly at the last message counts.
    let at_message = pr_facts(&[link(5, merged(10))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, at_message, at(200), &auto(Some(7))),
        Some(at(20))
    );
}

#[test]
fn a_merge_before_the_last_user_message_does_not_settle() {
    let state = quiet_thread();
    let facts = pr_facts(&[link(1, merged(9))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        None
    );
    // Inactivity still settles it later.
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(21 + 7 * DAY), &auto(Some(7))),
        Some(at(20))
    );
}

#[test]
fn only_a_message_the_person_wrote_moves_the_pr_anchor() {
    let mut events = finished(10, 20);
    events.push(ThreadEvent::MessageReceived {
        source: MessageSource::Automatic,
        at: at(50),
    });
    let state = state_after(&events);
    // An automatic wake at 50 is not the person coming back.
    let facts = pr_facts(&[link(5, merged(40))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        Some(at(50))
    );
}

#[test]
fn a_pr_that_ended_before_the_thread_existed_does_not_settle_it() {
    let state = apply_all(ThreadState::new(at(100)), &finished(110, 120));
    let facts = pr_facts(&[link(105, merged(99))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        None
    );
}

#[test]
fn a_fresh_close_settles_and_a_stale_one_is_read_again_first() {
    let state = quiet_thread();
    let now = at(1000);
    let fresh = pr_facts(&[link(5, closed(100, 1000 - 60))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, fresh, now, &auto(Some(7))),
        Some(at(20))
    );
    assert!(!needs_close_confirmation(
        &state,
        fresh,
        now,
        &auto(Some(7))
    ));

    let stale = pr_facts(&[link(5, closed(100, 1000 - 121))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, stale, now, &auto(Some(7))),
        None
    );
    assert!(needs_close_confirmation(&state, stale, now, &auto(Some(7))));

    // A close the person wrote after needs no read: it would not settle.
    let old = pr_facts(&[link(5, closed(9, 0))]);
    assert!(!needs_close_confirmation(&state, old, now, &auto(Some(7))));
}

#[test]
fn a_closed_pr_settles_even_with_settle_on_merge_off() {
    let state = quiet_thread();
    let off = ThreadLifecycleSettings {
        settle_on_merge: false,
        ..auto(Some(7))
    };
    let facts = pr_facts(&[link(5, closed(100, 199))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &off),
        Some(at(20))
    );
}

#[test]
fn settle_on_merge_off_leaves_a_merged_thread_to_inactivity() {
    let state = quiet_thread();
    let off = ThreadLifecycleSettings {
        settle_on_merge: false,
        ..auto(Some(7))
    };
    let facts = pr_facts(&[link(5, merged(100))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &off),
        None
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(21 + 7 * DAY), &off),
        Some(at(20))
    );
}

#[test]
fn with_inactivity_never_and_settle_on_merge_off_nothing_settles() {
    let state = quiet_thread();
    let off = ThreadLifecycleSettings {
        settle_on_merge: false,
        ..auto(None)
    };
    let facts = pr_facts(&[link(5, closed(100, 199))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &off),
        None
    );
    assert!(!needs_close_confirmation(&state, facts, at(200), &off));
    // Never alone still lets a merge settle.
    let merged_facts = pr_facts(&[link(5, merged(100))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, merged_facts, at(200), &auto(None)),
        Some(at(20))
    );
}

#[test]
fn an_open_link_blocks_pr_settling_but_not_inactivity() {
    let state = quiet_thread();
    let facts = pr_facts(&[link(5, merged(100)), link(6, PullRequestLinkState::Open)]);
    assert_eq!(facts.pull_request, PullRequestOutcome::NotEnded);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        None
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(21 + 7 * DAY), &auto(Some(7))),
        Some(at(20))
    );
}

#[test]
fn an_unknown_link_blocks_pr_settling_but_not_inactivity() {
    let state = quiet_thread();
    let facts = pr_facts(&[link(5, merged(100)), link(6, PullRequestLinkState::Unknown)]);
    assert_eq!(facts.pull_request, PullRequestOutcome::NotEnded);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &auto(Some(7))),
        None
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(21 + 7 * DAY), &auto(Some(7))),
        Some(at(20))
    );
}

#[test]
fn a_link_added_after_its_pr_ended_is_ignored() {
    let state = quiet_thread();
    // Linked at 150 a PR that merged at 100: a record of finished work.
    let late = pr_facts(&[link(150, merged(100))]);
    assert_eq!(late.pull_request, PullRequestOutcome::None);
    assert_eq!(
        resolve_auto_settlement_at(&state, late, at(200), &auto(Some(7))),
        None
    );
    // Next to a counted link it changes nothing, even though it ended later.
    let mixed = pr_facts(&[link(150, merged(100)), link(5, merged(60))]);
    assert_eq!(mixed.pull_request, PullRequestOutcome::Ended(merged(60)));
    // An ended PR with no time counts as ended before the link.
    let untimed = pr_facts(&[link(5, PullRequestLinkState::Merged { at: None })]);
    assert_eq!(untimed.pull_request, PullRequestOutcome::None);
}

#[test]
fn keep_pull_requests_still_lets_a_merge_settle() {
    let state = quiet_thread();
    let keep = ThreadLifecycleSettings {
        keep_pull_requests: true,
        ..auto(Some(7))
    };
    let facts = pr_facts(&[link(5, merged(100))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, facts, at(200), &keep),
        Some(at(20))
    );
    // But a merge before the last message leaves the thread kept for good.
    let early = pr_facts(&[link(1, merged(9))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, early, at(1000 * DAY), &keep),
        None
    );
    let open = pr_facts(&[link(1, PullRequestLinkState::Open)]);
    assert_eq!(
        resolve_auto_settlement_at(&state, open, at(1000 * DAY), &keep),
        None
    );
}

#[test]
fn the_link_that_ended_last_decides() {
    let state = quiet_thread();
    let off = ThreadLifecycleSettings {
        settle_on_merge: false,
        ..auto(Some(7))
    };
    // Closed at 100, then another merged at 150: the merge decides, and with
    // settle-on-merge off nothing settles.
    let merge_last = pr_facts(&[link(5, closed(100, 199)), link(6, merged(150))]);
    assert_eq!(
        merge_last.pull_request,
        PullRequestOutcome::Ended(merged(150))
    );
    assert_eq!(
        resolve_auto_settlement_at(&state, merge_last, at(200), &off),
        None
    );
    // The other way round the close decides and settles.
    let close_last = pr_facts(&[link(5, merged(100)), link(6, closed(150, 199))]);
    assert_eq!(
        resolve_auto_settlement_at(&state, close_last, at(200), &off),
        Some(at(20))
    );
    // Of two merges, the later one is picked whatever the link order.
    let both = pr_facts(&[link(5, merged(300)), link(6, merged(150))]);
    assert_eq!(both.pull_request, PullRequestOutcome::Ended(merged(300)));
}

#[test]
fn a_pr_does_not_settle_a_thread_that_is_not_a_candidate() {
    let facts = pr_facts(&[link(5, merged(100))]);
    let pinned = state_after(
        &[
            finished(10, 20),
            vec![ThreadEvent::Pinned {
                order_key: None,
                at: at(30),
            }],
        ]
        .concat(),
    );
    assert_eq!(
        resolve_auto_settlement_at(&pinned, facts, at(200), &auto(Some(7))),
        None
    );
    let watched = LinkFacts {
        watched: true,
        ..facts
    };
    assert_eq!(
        resolve_auto_settlement_at(&quiet_thread(), watched, at(200), &auto(Some(7))),
        None
    );
}

/// A subagent's hand shown on an idle parent (its approval or secret card,
/// ADR-151) returns the parent to where it was, not to a run that does not
/// exist; and the last of two hands decides, not the first.
#[test]
fn a_hand_on_an_idle_thread_returns_it_to_its_settled_phase() {
    let mut events = sent(1);
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Completed,
        at: at(2),
    });
    events.push(ThreadEvent::QuestionAsked {
        at: at(3),
        first_asked_at: None,
    });
    events.push(ThreadEvent::ApprovalRequested { at: at(4) });
    let waiting = state_after(&events);
    assert_eq!(waiting.phase, Phase::AwaitingApproval);

    events.push(ThreadEvent::ApprovalResolved { at: at(5) });
    let one_left = state_after(&events);
    assert_eq!(one_left.phase, Phase::AwaitingApproval);
    assert!(one_left.pending_question);

    events.push(ThreadEvent::QuestionAnswered {
        at: at(6),
        automatic: false,
    });
    let answered = state_after(&events);
    assert_eq!(
        answered.phase,
        Phase::Completed {
            status: TurnStatus::Completed
        }
    );
    assert_eq!(answered.agent_state, AgentState::Done);

    // A hand inside a running turn still goes back to the run.
    let mut running = sent(1);
    running.push(ThreadEvent::QuestionAsked {
        at: at(2),
        first_asked_at: None,
    });
    running.push(ThreadEvent::QuestionAnswered {
        at: at(3),
        automatic: false,
    });
    let state = state_after(&running);
    assert_eq!(state.phase, Phase::Running);
    assert_eq!(state.agent_state, AgentState::Thinking);
}

/// ADR-151: overlapping waits. A subagent's card can stay up across its
/// parent's turn ending, a usage pause and the pause's release. Whatever
/// order they come in, the thread waits on the person while a hand is up,
/// and the last hand returns it to the phase underneath: a pause comes back
/// as Scheduled or RateLimited from the auto-resume setting of that moment.
#[test]
fn the_last_hand_returns_a_thread_to_the_phase_underneath() {
    let limit = |auto_resume| ThreadEvent::UsageLimitHit {
        reset_at: None,
        auto_resume,
        at: at(3),
    };
    let ask = ThreadEvent::QuestionAsked {
        at: at(4),
        first_asked_at: None,
    };
    let answer = ThreadEvent::QuestionAnswered {
        at: at(9),
        automatic: false,
    };
    let cases: Vec<(&str, Vec<ThreadEvent>, Phase, AgentState)> = vec![
        (
            "a pause, then a card, then the answer",
            vec![limit(true), ask.clone(), answer.clone()],
            Phase::RateLimited,
            AgentState::Scheduled,
        ),
        (
            "a card, then a pause, then the answer",
            vec![ask.clone(), limit(false), answer.clone()],
            Phase::RateLimited,
            AgentState::RateLimited,
        ),
        (
            "auto-resume turned on while the card waits",
            vec![
                limit(false),
                ask.clone(),
                ThreadEvent::LimitAutoResumeSet {
                    auto_resume: true,
                    at: at(5),
                },
                answer.clone(),
            ],
            Phase::RateLimited,
            AgentState::Scheduled,
        ),
        (
            "the pause released while the card waits",
            vec![
                limit(true),
                ask.clone(),
                ThreadEvent::LimitResumeReleased { at: at(6) },
                answer.clone(),
            ],
            Phase::Running,
            AgentState::Thinking,
        ),
        (
            "the turn ended under the card",
            vec![
                ThreadEvent::TurnCompleted {
                    status: TurnStatus::Completed,
                    at: at(2),
                },
                ask.clone(),
                answer.clone(),
            ],
            Phase::Completed {
                status: TurnStatus::Completed,
            },
            AgentState::Done,
        ),
    ];
    for (name, tail, phase, agent_state) in cases {
        let mut events = sent(1);
        events.extend(tail);
        let answered = events.pop().expect("an answer");
        let waiting = state_after(&events);
        assert_eq!(
            waiting.phase,
            Phase::AwaitingApproval,
            "{name}: not waiting"
        );
        assert_eq!(
            waiting.agent_state,
            AgentState::AwaitingApproval,
            "{name}: not waiting"
        );
        events.push(answered);
        let after = state_after(&events);
        assert_eq!(after.phase, phase, "{name}");
        assert_eq!(after.agent_state, agent_state, "{name}");
        assert!(!after.phase.is_active() || phase.is_active(), "{name}");
    }
}

/// GPT P1 / Opus P2 r4 (ADR-151): a snooze over a subagent's question shown
/// on its parent holds through the parent's turn ending (the daemon raises
/// the same question again, keeping when it was first asked), through rein
/// closing it without the person (a timeout, a cleanup, a restart) and
/// through a replay of the stored events. Only a person's answer ends it.
#[test]
fn a_snooze_over_a_shown_question_holds_until_the_person_answers() {
    let mut events = sent(1);
    events.push(ThreadEvent::QuestionAsked {
        at: at(3),
        first_asked_at: None,
    });
    events.push(ThreadEvent::Snooze {
        until: Some(at(1000)),
        at: at(5),
    });
    assert!(effective_snoozed(&state_after(&events), at(6)));

    // The parent's turn ends and the daemon raises the child's question
    // again over it.
    events.push(ThreadEvent::TurnCompleted {
        status: TurnStatus::Completed,
        at: at(7),
    });
    events.push(ThreadEvent::QuestionAsked {
        at: at(7),
        first_asked_at: Some(at(3)),
    });
    let raised_again = state_after(&events);
    assert!(raised_again.pending_question);
    assert_eq!(raised_again.question_asked_at, Some(at(3)));
    assert!(
        effective_snoozed(&raised_again, at(8)),
        "the same question raised again woke the snooze"
    );

    // Nobody answered: rein closes it.
    events.push(ThreadEvent::QuestionAnswered {
        at: at(9),
        automatic: true,
    });
    let closed = state_after(&events);
    assert!(!closed.pending_question);
    assert!(
        effective_snoozed(&closed, at(10)),
        "a timeout or cleanup ended the snooze"
    );

    // The stored events replay to the same snooze.
    let stored = serde_json::to_string(&events).expect("store");
    let replayed: Vec<ThreadEvent> = serde_json::from_str(&stored).expect("read back");
    assert_eq!(replayed, events);
    assert!(effective_snoozed(&state_after(&replayed), at(10)));

    // A person's answer ends the snooze, as in T3.
    let mut answered = events.clone();
    answered.pop();
    answered.push(ThreadEvent::QuestionAnswered {
        at: at(9),
        automatic: false,
    });
    assert!(!effective_snoozed(&state_after(&answered), at(10)));
}

/// Events stored before the flags existed read as a fresh question and a
/// person's answer, and the flags stay out of the JSON when unset.
#[test]
fn question_events_from_before_the_flags_read_as_before() {
    let asked: ThreadEvent =
        serde_json::from_str(r#"{"type":"question_asked","at":"2026-01-01T00:00:03Z"}"#)
            .expect("asked");
    assert!(matches!(
        asked,
        ThreadEvent::QuestionAsked {
            first_asked_at: None,
            ..
        }
    ));
    let answered: ThreadEvent =
        serde_json::from_str(r#"{"type":"question_answered","at":"2026-01-01T00:00:09Z"}"#)
            .expect("answered");
    assert!(matches!(
        answered,
        ThreadEvent::QuestionAnswered {
            automatic: false,
            ..
        }
    ));
    let written = serde_json::to_string(&answered).expect("write");
    assert!(!written.contains("automatic"), "{written}");
}

/// GPT P2 r4 (ADR-151): a parent that works on while a subagent's card is
/// shown on it keeps showing that it needs the person; its progress stays
/// underneath, and the answer returns it to the run.
#[test]
fn progress_under_a_raised_hand_stays_underneath_it() {
    let mut events = sent(1);
    events.push(ThreadEvent::QuestionAsked {
        at: at(2),
        first_asked_at: None,
    });
    events.push(ThreadEvent::AgentStateChanged {
        state: AgentState::Thinking,
        at: at(3),
    });
    events.push(ThreadEvent::AgentStateChanged {
        state: AgentState::RunningTool,
        at: at(4),
    });
    let waiting = state_after(&events);
    assert_eq!(waiting.phase, Phase::AwaitingApproval);
    assert_eq!(waiting.agent_state, AgentState::AwaitingApproval);
    assert!(
        !waiting.shows_progress(AgentState::Thinking),
        "a delta under the hand would be journaled as progress"
    );

    events.push(ThreadEvent::QuestionAnswered {
        at: at(5),
        automatic: false,
    });
    let answered = state_after(&events);
    assert_eq!(answered.phase, Phase::Running);
    assert_eq!(answered.agent_state, AgentState::Thinking);
    assert!(answered.shows_progress(AgentState::RunningTool));
}

/// GPT P1 / Opus P2 r4 (ADR-151): a pause kept under a raised hand is still
/// a pause, so turning its auto-resume off reaches it and the last answer
/// shows it paused, not Scheduled.
#[test]
fn a_pause_under_a_hand_is_still_paused() {
    let mut events = sent(1);
    events.push(ThreadEvent::QuestionAsked {
        at: at(2),
        first_asked_at: None,
    });
    assert!(!state_after(&events).usage_paused());
    events.push(ThreadEvent::UsageLimitHit {
        reset_at: None,
        auto_resume: true,
        at: at(3),
    });
    let paused = state_after(&events);
    assert_eq!(paused.phase, Phase::AwaitingApproval);
    assert!(paused.usage_paused());
    events.push(ThreadEvent::LimitAutoResumeSet {
        auto_resume: false,
        at: at(4),
    });
    events.push(ThreadEvent::QuestionAnswered {
        at: at(5),
        automatic: false,
    });
    let answered = state_after(&events);
    assert_eq!(answered.phase, Phase::RateLimited);
    assert_eq!(answered.agent_state, AgentState::RateLimited);
}

/// Every kind of lifecycle event at `at`, picked by `pick`: hands raised with
/// and without a turn, pauses, rewinds, host losses and placements.
fn any_event(pick: u64, at: DateTime<Utc>) -> ThreadEvent {
    let flag = pick % 2 == 0;
    let key = format!("k{}", pick % 5);
    match (pick / 2) % 24 {
        0 => ThreadEvent::TurnQueued { at },
        1 | 2 => ThreadEvent::TurnStarted { at },
        3..=5 => ThreadEvent::AgentStateChanged {
            state: if flag {
                AgentState::RunningTool
            } else {
                AgentState::Thinking
            },
            at,
        },
        6 | 7 => ThreadEvent::TurnCompleted {
            status: if flag {
                TurnStatus::Completed
            } else {
                TurnStatus::Failed
            },
            at,
        },
        8 => ThreadEvent::ApprovalRequested { at },
        9 => ThreadEvent::ApprovalResolved { at },
        10 => ThreadEvent::QuestionAsked {
            at,
            first_asked_at: flag.then_some(at - Duration::seconds(9)),
        },
        11 => ThreadEvent::QuestionAnswered {
            at,
            automatic: flag,
        },
        12 => ThreadEvent::UsageLimitHit {
            reset_at: flag.then_some(at + Duration::hours(1)),
            auto_resume: flag,
            at,
        },
        13 => ThreadEvent::LimitAutoResumeSet {
            auto_resume: flag,
            at,
        },
        14 => ThreadEvent::LimitResumeReleased { at },
        15 => ThreadEvent::HostLost { at },
        16 => ThreadEvent::HostRestored { at },
        17 => ThreadEvent::Rewound {
            removed_turns: 1 + u32::from(flag),
            at,
        },
        18 => ThreadEvent::MessageReceived {
            source: if flag {
                MessageSource::User
            } else {
                MessageSource::Automatic
            },
            at,
        },
        19 => ThreadEvent::GuestRequestAdded {
            request_id: key,
            at,
        },
        20 => ThreadEvent::GuestRequestRemoved {
            request_id: key,
            at,
        },
        21 => ThreadEvent::Snooze {
            until: flag.then_some(at + Duration::days(1)),
            at,
        },
        22 => ThreadEvent::Pinned {
            order_key: Some(key),
            at,
        },
        _ => ThreadEvent::Settled {
            settled_at: at,
            auto: flag,
            migrated: false,
            at,
        },
    }
}

/// ADR-263: a state stored part-way and read back folds the rest of the log to
/// exactly what the whole log folds to, wherever it was stored. The clock
/// jumps back now and then, as a corrected one does.
#[test]
fn a_stored_state_continues_like_the_whole_log() {
    for seed in 1..=60_u64 {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random >> 8
        };
        let mut clock = 0_i64;
        let events: Vec<ThreadEvent> = (0..60)
            .map(|_| {
                clock += (next() % 40) as i64 - 8;
                any_event(next(), ms(clock * 250 + 1))
            })
            .collect();
        let whole = state_after(&events);
        for split in 0..=events.len() {
            let (before, after) = events.split_at(split);
            let json = serde_json::to_string(&state_after(before)).expect("write");
            let stored: ThreadState = serde_json::from_str(&json).expect("read");
            assert_eq!(stored, state_after(before), "seed {seed}, split {split}");
            assert_eq!(
                apply_all(stored, after),
                whole,
                "seed {seed}, split {split}"
            );
        }
    }
}
