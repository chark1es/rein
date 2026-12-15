//! ADR-144 on a real manager: a goal set with `/goal` keeps the agent
//! working turn after turn until it is met, stops at the turn cap, pauses
//! when the person stops it, survives a restart, waits out a usage limit,
//! and follows Claude Code's own `/goal`.

use rein_harness::NativeGoalReport;
use rein_protocol::{GOAL_TURN_CAP, GoalCommand, GoalDriver, GoalHalt, GoalStatus, ThreadGoal};

use super::*;

fn text(text: &str) -> HarnessEvent {
    HarnessEvent::TextDelta { text: text.into() }
}

fn completed(status: TurnStatus) -> HarnessEvent {
    HarnessEvent::TurnCompleted {
        status,
        usage: Usage::default(),
    }
}

fn reply(words: &str) -> Vec<HarnessEvent> {
    vec![text(words), completed(TurnStatus::Completed)]
}

fn set(objective: &str) -> GoalCommand {
    GoalCommand::Set {
        objective: objective.into(),
    }
}

async fn goal(manager: &ThreadManager, thread_id: &ThreadId) -> Option<ThreadGoal> {
    manager
        .thread_goal(thread_id, GoalCommand::Show, None)
        .await
        .expect("show")
}

/// Completions on `events` until the goal is no longer active, with whether
/// each said the goal goes on.
async fn completions_until_goal_ends(
    manager: &ThreadManager,
    thread_id: &ThreadId,
    events: &mut broadcast::Receiver<WireEvent>,
) -> Vec<bool> {
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Event::TurnCompleted { goal_continues, .. } = next_event(events).await.event {
                seen.push(goal_continues);
                if !goal_continues
                    && goal(manager, thread_id)
                        .await
                        .is_none_or(|goal| !goal.is_active())
                {
                    return;
                }
            }
        }
    })
    .await
    .expect("the goal ended");
    seen
}

struct Setup {
    manager: ThreadManager,
    thread_id: ThreadId,
    events: broadcast::Receiver<WireEvent>,
    _workspace: tempfile::TempDir,
}

/// A thread on `harness` whose first turn completed.
async fn thread_on(harness: FakeHarness) -> Setup {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    Setup {
        manager,
        thread_id: created.thread_id,
        events,
        _workspace: workspace,
    }
}

#[tokio::test]
async fn rein_keeps_the_agent_working_until_it_says_the_goal_is_met() {
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        reply("fixed the parser, two tests left"),
        reply("all green\n\nGOAL MET"),
    ])
    .with_sent_prompts();
    let mut setup = thread_on(harness).await;
    let started = setup
        .manager
        .thread_goal(
            &setup.thread_id,
            set("all tests pass"),
            Some(GoalDriver::Rein),
        )
        .await
        .expect("set")
        .expect("goal");
    assert_eq!(started.status, GoalStatus::Active);
    assert_eq!(started.turn_cap, Some(GOAL_TURN_CAP));

    let continues =
        completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    // The first goal turn went on in the same step; the second met it.
    assert_eq!(continues, vec![true, false]);
    let met = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.turns, 2);

    let sent = prompts.get();
    assert!(
        sent.iter()
            .any(|prompt| prompt.starts_with("Goal: all tests pass"))
    );
    assert!(
        sent.iter()
            .any(|prompt| prompt.contains("(turn 2 of 20): all tests pass"))
    );
    let summary = setup
        .manager
        .thread_summary(&setup.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.goal.map(|goal| goal.status), Some(GoalStatus::Met));
}

#[tokio::test]
async fn a_goal_that_is_never_met_stops_at_the_turn_cap() {
    // The echo harness never says the goal is met.
    let mut setup = thread_on(FakeHarness::new()).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    let continues =
        completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    assert_eq!(continues.len(), GOAL_TURN_CAP as usize);
    assert!(!continues.last().copied().unwrap_or(true));
    let stopped = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(stopped.status, GoalStatus::Stopped);
    assert_eq!(stopped.halt, Some(GoalHalt::TurnCap));
    assert_eq!(stopped.turns, GOAL_TURN_CAP);
    assert_eq!(
        setup.manager.thread_queue_len(&setup.thread_id).await,
        Some(0),
        "a capped goal queued another turn"
    );
}

#[tokio::test]
async fn the_agent_saying_it_is_blocked_stops_the_goal_with_its_reason() {
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        reply("I tried.\nGOAL BLOCKED: the deploy key is missing"),
    ]);
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("deploy"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    let stopped = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(stopped.halt, Some(GoalHalt::Blocked));
    assert_eq!(stopped.note.as_deref(), Some("the deploy key is missing"));
}

#[tokio::test]
async fn stopping_a_goal_turn_pauses_the_goal_and_resume_goes_on() {
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    // The goal's first turn is held open; the person stops it.
    wait_for_turn(&setup.manager, &setup.thread_id).await;
    setup
        .manager
        .interrupt(&setup.thread_id)
        .await
        .expect("stop");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    let paused = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.halt, Some(GoalHalt::Interrupted));
    assert!(!setup.manager.thread_is_busy(&setup.thread_id).await);

    let resumed = setup
        .manager
        .thread_goal(
            &setup.thread_id,
            GoalCommand::Resume,
            Some(GoalDriver::Rein),
        )
        .await
        .expect("resume")
        .expect("goal");
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.turns, 0);
    wait_for_turn(&setup.manager, &setup.thread_id).await;

    // A pause stops the goal's running turn and keeps the goal.
    let paused = setup
        .manager
        .thread_goal(&setup.thread_id, GoalCommand::Pause, Some(GoalDriver::Rein))
        .await
        .expect("pause")
        .expect("goal");
    assert_eq!(paused.halt, Some(GoalHalt::Paused));
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    let after = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(after.status, GoalStatus::Paused);
    assert_eq!(after.halt, Some(GoalHalt::Paused));
    gate.release();
}

#[tokio::test]
async fn a_new_goal_stops_the_running_turn_and_starts_its_own() {
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, prompts) = harness.with_sent_prompts();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .send_message(&setup.thread_id, "long task".into(), Vec::new())
        .await
        .expect("send");
    wait_for_turn(&setup.manager, &setup.thread_id).await;
    let started = setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set")
        .expect("goal");
    assert_eq!(started.status, GoalStatus::Active);
    // The person's running turn is stopped; it neither counts nor pauses.
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    let after = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(after.status, GoalStatus::Active);
    assert_eq!(after.turns, 0);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !prompts
            .get()
            .iter()
            .any(|prompt| prompt.starts_with("Goal: ship it"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the goal's own turn started");
    // Clearing while the goal is the work under way stops it too.
    assert_eq!(
        setup
            .manager
            .thread_goal(&setup.thread_id, GoalCommand::Clear, None)
            .await
            .expect("clear"),
        None
    );
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    gate.release();
}

#[tokio::test]
async fn the_goal_survives_a_restart() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_journal(
        FakeHarness::with_session_scripts(vec![
            reply("hi"),
            reply("working on it\nGOAL BLOCKED: need the token"),
        ]),
        host.clone(),
        Arc::clone(&journal),
    )
    .await;
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("release 2.7"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    completions_until_goal_ends(&manager, &thread_id, &mut events).await;
    let before = goal(&manager, &thread_id).await.expect("goal");
    manager.shutdown().await;
    drop(manager);

    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let after = goal(&reopened, &thread_id)
        .await
        .expect("goal after restart");
    assert_eq!(after, before);
    assert_eq!(after.status, GoalStatus::Stopped);
    assert_eq!(after.note.as_deref(), Some("need the token"));
}

#[tokio::test]
async fn a_usage_limit_with_a_resume_armed_keeps_the_goal_and_the_resume_goes_on() {
    let reset_at = Utc::now() + chrono::Duration::hours(2);
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            text("halfway"),
            HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            completed(TurnStatus::TokenLimit),
        ],
        reply("finished\nGOAL MET"),
    ]);
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let manager = open_test_manager(harness, host.clone()).await;
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    manager.set_meter(Arc::clone(&meter));
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::TokenLimit);
    let waiting = goal(&manager, &thread_id).await.expect("goal");
    // The armed resume continues the goal's work; rein adds nothing now.
    assert_eq!(waiting.status, GoalStatus::Active);
    assert_eq!(waiting.turns, 0);
    assert_eq!(manager.thread_queue_len(&thread_id).await, Some(0));

    // The resume runs; its turn counts toward the goal and meets it.
    manager.resume_now(&thread_id).await.expect("resume now");
    completions_until_goal_ends(&manager, &thread_id, &mut events).await;
    let met = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.turns, 1);
}

#[tokio::test]
async fn a_usage_limit_without_a_resume_pauses_the_goal() {
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![text("halfway"), completed(TurnStatus::TokenLimit)],
    ]);
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::TokenLimit
    );
    let paused = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.halt, Some(GoalHalt::UsageLimit));
}

#[tokio::test]
async fn claude_codes_own_goal_is_sent_as_its_command_and_followed() {
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "all tests pass".into(),
                },
            },
            text("running the tests"),
            HarnessEvent::Goal {
                report: NativeGoalReport::NotMet {
                    reason: Some("two tests fail".into()),
                },
            },
            text("fixed them"),
            completed(TurnStatus::Completed),
        ],
    ])
    .with_sent_prompts();
    let mut setup = thread_on(harness).await;
    let started = setup
        .manager
        .thread_goal(
            &setup.thread_id,
            set("all tests pass"),
            Some(GoalDriver::Harness),
        )
        .await
        .expect("set")
        .expect("goal");
    assert_eq!(started.driver, GoalDriver::Harness);
    assert_eq!(started.turn_cap, None);
    let continues =
        completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    // Claude held the turn open itself: one turn, and it met the goal.
    assert_eq!(continues, vec![false]);
    let met = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.note.as_deref(), Some("two tests fail"));
    assert!(
        prompts
            .get()
            .iter()
            .any(|prompt| prompt == "/goal all tests pass")
    );

    // Claude's goal cannot be paused.
    let refused = setup
        .manager
        .thread_goal(
            &setup.thread_id,
            GoalCommand::Pause,
            Some(GoalDriver::Harness),
        )
        .await;
    assert!(matches!(refused, Err(ManagerError::Refused { .. })));
}

#[tokio::test]
async fn a_harness_without_goals_is_refused_and_show_answers_none() {
    let setup = thread_on(FakeHarness::new()).await;
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    let refused = setup
        .manager
        .thread_goal(&setup.thread_id, set("ship"), None)
        .await;
    assert!(matches!(refused, Err(ManagerError::Refused { .. })));
    let empty = setup
        .manager
        .thread_goal(&setup.thread_id, set("   "), Some(GoalDriver::Rein))
        .await;
    assert!(matches!(empty, Err(ManagerError::InvalidRequest(_))));
}

/// Waits until the thread runs a turn.
async fn wait_for_turn(manager: &ThreadManager, thread_id: &ThreadId) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while manager.thread_turn_id(thread_id).await.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a turn started");
}
