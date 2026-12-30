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

/// A Codex fake that answers each prompt only once it is written, echoing it
/// back, plus the prompts it was sent.
///
/// A thread switched onto Codex must not use a session script: the script's
/// first reply plays as the session starts, and after a switch the prompt
/// waits on the history handoff before it is written. A completion read in
/// that window can never be the turn's own, so the pump drops it and the turn
/// never ends; whether the test passed came down to scheduling (CI run
/// 49612894838).
fn codex_that_answers_its_prompt() -> (FakeHarness, rein_harness::SentPrompts) {
    FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_sent_prompts()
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
                    objective: "all tests pass".into(),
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

/// The goal's own prompts in what a harness was sent.
fn goal_prompts(prompts: &rein_harness::SentPrompts, start: &str) -> usize {
    prompts
        .get()
        .iter()
        .filter(|prompt| prompt.starts_with(start))
        .count()
}

/// Waits until `prompts` holds `count` prompts.
async fn wait_for_prompts(prompts: &rein_harness::SentPrompts, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while prompts.get().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} prompts were sent: {:?}", prompts.get()));
}

/// GPT P0: a blocked reply that repeats a value the person gave a secret
/// card is redacted before the goal keeps any of it, in the goal a client
/// reads, the summary it is published on and the row a restart reads back.
#[tokio::test]
async fn a_goal_note_never_keeps_a_secret_card_value() {
    use crate::secret_requests::{Answered, SecretRequests};
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    // Every turn runs until the gate opens: the first turn takes the card.
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let redactor = Arc::new(crate::mcp_server::Redactor::new());
    redactor.set_delivered(service.delivered());
    manager.set_redactor(Arc::clone(&redactor));
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "deploy it"))
        .await
        .expect("create")
        .thread_id;
    wait_for_turn(&manager, &thread_id).await;
    let turn = manager
        .active_turn_admission(&thread_id)
        .await
        .expect("a running turn")
        .0;
    let now = Utc::now();
    let card = rein_protocol::SecretRequest {
        request_id: "sr_goal".into(),
        label: "Deploy key".into(),
        reason: "The deploy needs it.".into(),
        url: None,
        fields: vec![rein_protocol::SecretRequestField {
            name: "value".into(),
            label: "Deploy key".into(),
            placeholder: None,
            secret: true,
        }],
        delivery: rein_protocol::SecretDelivery::File,
        created_at: now,
        expires_at: now + chrono::TimeDelta::minutes(10),
        asked_in: None,
    };
    let mut answer = match manager
        .open_secret_request(&thread_id, Some(&turn), &service, None, card)
        .await
        .expect("open")
    {
        OpenedSecret::Opened { answer, .. } => answer,
        _ => panic!("the card did not open"),
    };
    let secret = ["gk", &"Q7v".repeat(9)].concat();
    service
        .answer(
            &thread_id,
            "sr_goal",
            rein_protocol::SecretAnswer::Save {
                values: rein_protocol::SecretValues(
                    [("value".to_owned(), secret.clone())].into_iter().collect(),
                ),
            },
        )
        .expect("answer");
    assert!(matches!(answer.try_recv(), Ok(Answered::Saved(_))));

    // The goal stops the first turn and starts its own; the person's next
    // message (the echo harness repeats it) ends with a blocked line that
    // quotes the value, and its turn counts toward the goal.
    manager
        .thread_goal(&thread_id, set("deploy"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    manager
        .send_message(
            &thread_id,
            format!("status?\nGOAL BLOCKED: the key {secret} is refused"),
            Vec::new(),
        )
        .await
        .expect("send");
    let mut events = manager.subscribe();
    gate.release();
    let published = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Event::ThreadUpserted(summary) = next_event(&mut events).await.event
                && let Some(goal) = summary.goal
                && goal.status == GoalStatus::Stopped
            {
                return goal;
            }
        }
    })
    .await
    .expect("the goal stopped");
    let expected = "the key [redacted] is refused";
    assert_eq!(published.note.as_deref(), Some(expected));
    let shown = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(shown.halt, Some(GoalHalt::Blocked));
    assert_eq!(shown.note.as_deref(), Some(expected));
    manager.shutdown().await;
    drop(manager);
    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let stored = goal(&reopened, &thread_id).await.expect("goal");
    assert_eq!(stored.note.as_deref(), Some(expected));
    assert!(!format!("{stored:?}").contains(&secret));
}

/// A thread on the scripted harness whose goal turn hit a usage limit that
/// armed a resume, with the meter that holds the schedule.
async fn limited_goal(
    journal: Arc<dyn Journal>,
    meter: Arc<rein_meter::MeterHub>,
) -> (ThreadManager, ThreadId, HostId, tempfile::TempDir) {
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
    ]);
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let manager = open_test_manager_with_journal(harness, host.clone(), journal).await;
    manager.set_meter(meter);
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::TokenLimit);
    (manager, thread_id, host, workspace)
}

async fn armed(meter: &rein_meter::MeterHub, thread_id: &ThreadId) -> bool {
    meter
        .schedules()
        .await
        .expect("schedules")
        .iter()
        .any(|schedule| {
            &schedule.thread_id == thread_id
                && matches!(
                    schedule.state,
                    ResumeState::Scheduled | ResumeState::Waiting
                )
        })
}

/// GPT P0: pausing or clearing a goal whose turn ended on a usage limit
/// cancels the resume armed for it, durably: neither the timer nor a restart
/// starts a paid turn for a goal the person stopped.
#[tokio::test]
async fn pausing_or_clearing_a_goal_cancels_its_armed_resume_across_a_restart() {
    for command in [GoalCommand::Pause, GoalCommand::Clear] {
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
        let (manager, thread_id, host, _workspace) =
            limited_goal(Arc::clone(&journal), Arc::clone(&meter)).await;
        assert!(armed(&meter, &thread_id).await, "the limit armed a resume");

        manager
            .thread_goal(&thread_id, command.clone(), Some(GoalDriver::Rein))
            .await
            .expect("goal command");
        assert!(
            !armed(&meter, &thread_id).await,
            "{command:?} left the resume armed"
        );
        assert!(manager.resume_now(&thread_id).await.is_err());
        manager.shutdown().await;
        drop(manager);

        let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
        reopened.set_meter(Arc::clone(&meter));
        assert!(!armed(&meter, &thread_id).await);
        assert!(reopened.resume_now(&thread_id).await.is_err());
        assert!(!reopened.turn_in_flight(&thread_id).await);
        reopened.shutdown().await;
    }
}

/// Opus P2: cancelling the armed resume leaves nothing to go on with the
/// goal, so it pauses with the limit as its reason.
#[tokio::test]
async fn cancelling_the_armed_resume_pauses_the_goal() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    let (manager, thread_id, _host, _workspace) = limited_goal(journal, Arc::clone(&meter)).await;
    assert_eq!(
        goal(&manager, &thread_id).await.map(|goal| goal.status),
        Some(GoalStatus::Active)
    );
    manager.cancel_resume(&thread_id).await.expect("cancel");
    let paused = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.halt, Some(GoalHalt::UsageLimit));
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert_eq!(
        summary.goal.map(|goal| goal.status),
        Some(GoalStatus::Paused)
    );
}

/// GPT P0: with A running and B queued, a new goal stops A and starts the
/// goal's prompt, not B. Clearing the goal then stops the goal's turn and B
/// runs; no goal prompt is left to run after it.
#[tokio::test]
async fn a_new_goal_runs_ahead_of_the_queue_and_a_clear_leaves_no_goal_prompt() {
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, prompts) = harness.with_sent_prompts();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .send_message(&setup.thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    wait_for_prompts(&prompts, 2).await;
    setup
        .manager
        .send_message(&setup.thread_id, "B follow-up".into(), Vec::new())
        .await
        .expect("queue B");
    let sent_before = prompts.get().len();

    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    wait_for_prompts(&prompts, sent_before + 1).await;
    assert!(
        prompts.get()[sent_before].starts_with("Goal: ship it"),
        "the goal's prompt did not start next: {:?}",
        prompts.get()
    );
    assert_eq!(
        setup.manager.thread_queue_len(&setup.thread_id).await,
        Some(1),
        "B waits behind the goal's turn"
    );

    // Clearing while the goal's turn runs stops it; B runs next, and no goal
    // prompt is queued after B.
    setup
        .manager
        .thread_goal(&setup.thread_id, GoalCommand::Clear, None)
        .await
        .expect("clear");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    wait_for_prompts(&prompts, sent_before + 2).await;
    assert_eq!(prompts.get()[sent_before + 1], "B follow-up");
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    assert_eq!(
        setup.manager.thread_queue_len(&setup.thread_id).await,
        Some(0)
    );
    assert_eq!(
        goal_prompts(&prompts, "Continue working toward the goal"),
        0
    );
    gate.release();
}

/// GPT P0: the goal and its first prompt are one write. A refused write
/// leaves no goal behind, whichever write storage refuses.
#[tokio::test]
async fn a_refused_goal_send_leaves_no_goal() {
    for skip in [0, 1] {
        let journal = FlakyJournal::in_memory().await;
        let workspace = tempfile::tempdir().expect("workspace");
        let host = HostId::new("host_goals");
        let (harness, _gate) = FakeHarness::new().with_later_completion_gate();
        let manager = open_test_manager_with_journal(
            harness,
            host.clone(),
            Arc::clone(&journal) as Arc<dyn Journal>,
        )
        .await;
        let mut events = manager.subscribe();
        let thread_id = manager
            .create_thread(new_thread(host, workspace.path(), "hello"))
            .await
            .expect("create")
            .thread_id;
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        journal.fail_appends_after(skip, 1);
        let outcome = manager
            .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Rein))
            .await;
        let stored = goal(&manager, &thread_id).await;
        match outcome {
            Err(_) => assert_eq!(stored, None, "a refused send left its goal (skip {skip})"),
            // The send was accepted, and its goal with it.
            Ok(goal) => assert_eq!(stored, goal),
        }
    }
}

/// Both seats P1, on a rein-driven goal: a turn that ends while the thread
/// waits on CI counts nothing and starts nothing. Once the wait ends with
/// nothing running, rein starts the goal's next turn exactly once.
#[tokio::test]
async fn a_goal_waits_out_ci_without_using_turns_and_goes_on_once_it_ends() {
    let clock = Arc::new(ManualClock::new());
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        reply("pushed the fix; CI is running"),
        reply("CI is green\nGOAL MET"),
    ])
    .with_kind(HarnessKind::Codex)
    .with_sent_prompts();
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        harness,
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let mut events = manager.subscribe();
    let mut request = new_thread(host, workspace.path(), "hello");
    request.harness = HarnessKind::Codex;
    let thread_id = manager
        .create_thread(request)
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    // The agent marked its CI run with `background_wait`.
    let marked = manager
        .mark_background_wait(
            &thread_id,
            &["ci-run".into()],
            true,
            Some("CI".into()),
            Some(30),
        )
        .await
        .expect("thread");
    assert_eq!(marked.matched, ["ci-run"]);

    manager
        .thread_goal(&thread_id, set("CI green"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let held = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(held.status, GoalStatus::Active);
    assert_eq!(held.turns, 0, "a turn that ended into a wait was counted");
    assert_eq!(manager.thread_queue_len(&thread_id).await, Some(0));
    assert!(!manager.thread_is_busy(&thread_id).await);
    // The tick leaves it alone while it waits.
    manager.inner.tick().await;
    clock.advance(chrono::Duration::seconds(10));
    manager.inner.tick().await;
    assert!(!manager.turn_in_flight(&thread_id).await);

    // CI finished: the mark ends, and once the thread stayed released rein
    // starts the goal's next turn, once.
    manager
        .mark_background_wait(&thread_id, &["ci-run".into()], false, None, None)
        .await
        .expect("thread");
    manager.inner.tick().await;
    assert!(!manager.turn_in_flight(&thread_id).await);
    clock.advance(chrono::Duration::seconds(10));
    manager.inner.tick().await;
    manager.inner.tick().await;
    let continues = completions_until_goal_ends(&manager, &thread_id, &mut events).await;
    assert_eq!(continues, vec![false]);
    let met = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.turns, 1);
    assert_eq!(
        goal_prompts(&prompts, "Continue working toward the goal"),
        1
    );
}

/// Both seats P1, on Claude's own goal: a turn that ends while a background
/// agent runs is not the goal met; the turn after the work ends is.
#[tokio::test]
async fn a_claude_goal_is_not_met_while_background_work_runs() {
    let agent = rein_harness::NativeBackgroundTask {
        task_id: "bg_1".into(),
        kind: rein_protocol::WaitTaskKind::Agent,
        label: Some("run the suite".into()),
    };
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "all tests pass".into(),
                },
            },
            HarnessEvent::BackgroundWork {
                tasks: vec![agent],
                wakeup_at: None,
                crons: Vec::new(),
            },
            text("started the suite in the background"),
            completed(TurnStatus::Completed),
        ],
        vec![
            HarnessEvent::BackgroundWork {
                tasks: Vec::new(),
                wakeup_at: None,
                crons: Vec::new(),
            },
            text("all green"),
            completed(TurnStatus::Completed),
        ],
    ]);
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(
            &setup.thread_id,
            set("all tests pass"),
            Some(GoalDriver::Harness),
        )
        .await
        .expect("set");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );
    let waiting = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(
        waiting.status,
        GoalStatus::Active,
        "met while a background agent ran"
    );
    setup
        .manager
        .send_message(&setup.thread_id, "go on".into(), Vec::new())
        .await
        .expect("send");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );
    let met = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
}

/// GPT P1: Claude's usage limit is a limit and then a failed turn (see the
/// parser's `a_usage_limit_result_is_a_limit_then_a_failed_turn`). With the
/// resume armed the goal stays active, and the resumed turn counts.
#[tokio::test]
async fn a_claude_goal_waits_out_a_limit_the_parser_reports_as_a_failed_turn() {
    let reset_at = Utc::now() + chrono::Duration::hours(2);
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            text("halfway"),
            HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            completed(TurnStatus::Failed),
        ],
        reply("finished"),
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
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    next_turn_status(&mut events).await;
    let waiting = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(waiting.status, GoalStatus::Active);
    assert_eq!(waiting.halt, None);
    manager.resume_now(&thread_id).await.expect("resume now");
    completions_until_goal_ends(&manager, &thread_id, &mut events).await;
    let met = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.turns, 1);
}

/// Both seats P1: a planned stop mid-turn is not the person stopping the
/// goal. The goal stays active with its count, and Continue after the
/// restart counts once: here it is the goal's last turn.
#[tokio::test]
async fn a_restart_mid_goal_turn_keeps_the_goal_and_continue_counts_once() {
    for crash in [false, true] {
        let workspace = tempfile::tempdir().expect("workspace");
        let host = HostId::new("host_goals");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let (harness, _gate) = FakeHarness::new().with_later_completion_gate();
        let manager =
            open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
        let mut events = manager.subscribe();
        let thread_id = manager
            .create_thread(new_thread(host.clone(), workspace.path(), "hello"))
            .await
            .expect("create")
            .thread_id;
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        manager
            .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Rein))
            .await
            .expect("set");
        wait_for_turn(&manager, &thread_id).await;
        prompt_taken(&manager, &thread_id).await;
        // Near the cap: the goal has run all but its last turn.
        {
            let handle = manager.inner.handle(&thread_id).await.expect("thread");
            let mut record = handle.lock().await;
            if let Some(goal) = record.meta.goal.as_mut() {
                goal.turns = GOAL_TURN_CAP - 1;
            }
            manager
                .inner
                .emit(&mut record, Vec::new(), Vec::new())
                .await
                .expect("save");
        }
        if crash {
            drop(manager);
        } else {
            manager.shutdown().await;
            drop(manager);
        }

        let reopened =
            open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
        let kept = goal(&reopened, &thread_id).await.expect("goal");
        assert_eq!(kept.status, GoalStatus::Active, "crash {crash}");
        assert_eq!(kept.halt, None, "crash {crash}");
        assert_eq!(kept.turns, GOAL_TURN_CAP - 1, "crash {crash}");
        let cut = {
            let handle = reopened.inner.handle(&thread_id).await.expect("thread");
            let record = handle.lock().await;
            record
                .meta
                .restart
                .interrupted
                .as_ref()
                .expect("the restart marked the turn")
                .turn_id
                .clone()
        };
        let mut events = reopened.subscribe();
        reopened
            .continue_thread(&thread_id, &cut)
            .await
            .expect("continue");
        completions_until_goal_ends(&reopened, &thread_id, &mut events).await;
        let capped = goal(&reopened, &thread_id).await.expect("goal");
        assert_eq!(capped.status, GoalStatus::Stopped, "crash {crash}");
        assert_eq!(capped.halt, Some(GoalHalt::TurnCap), "crash {crash}");
        assert_eq!(capped.turns, GOAL_TURN_CAP, "crash {crash}");
        reopened.shutdown().await;
    }
}

/// An active goal a restart left with nothing to continue it (here, held
/// on a wait the restart ended) is paused as "rein restarted", and resuming
/// it keeps its count.
#[tokio::test]
async fn a_goal_a_restart_left_idle_is_paused_and_keeps_its_count() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let harness = FakeHarness::with_session_scripts(vec![reply("hi"), reply("waiting on CI")])
        .with_kind(HarnessKind::Codex);
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let mut request = new_thread(host.clone(), workspace.path(), "hello");
    request.harness = HarnessKind::Codex;
    let thread_id = manager
        .create_thread(request)
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .mark_background_wait(&thread_id, &["ci".into()], true, None, Some(30))
        .await
        .expect("thread");
    manager
        .thread_goal(&thread_id, set("CI green"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    {
        let handle = manager.inner.handle(&thread_id).await.expect("thread");
        let mut record = handle.lock().await;
        if let Some(goal) = record.meta.goal.as_mut() {
            goal.turns = 5;
        }
        manager
            .inner
            .emit(&mut record, Vec::new(), Vec::new())
            .await
            .expect("save");
    }
    manager.shutdown().await;
    drop(manager);

    let reopened = open_test_manager_with_journal(
        FakeHarness::new().with_kind(HarnessKind::Codex),
        host,
        journal,
    )
    .await;
    // The first tick looks at the goal, once the waits a restart keeps are
    // attached; the mark the restart ended is not one of them.
    reopened.inner.tick().await;
    let halted = goal(&reopened, &thread_id).await.expect("goal");
    assert_eq!(halted.turns, 5);
    assert_eq!(halted.status, GoalStatus::Paused);
    assert_eq!(halted.halt, Some(GoalHalt::Restarted));
    let resumed = reopened
        .thread_goal(&thread_id, GoalCommand::Resume, Some(GoalDriver::Rein))
        .await
        .expect("resume")
        .expect("goal");
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.turns, halted.turns);
    reopened.shutdown().await;
}

/// GPT + Opus P1: the settlement of the turn a new goal stopped is retried
/// when storage refuses it once. The retry still skips that turn: the new
/// goal stays active with no turn counted, and its prompt starts.
#[tokio::test]
async fn a_refused_settlement_still_skips_the_turn_a_new_goal_stopped() {
    let journal = FlakyJournal::in_memory().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(
        harness,
        host.clone(),
        Arc::clone(&journal) as Arc<dyn Journal>,
    )
    .await;
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&thread_id, "long task".into(), Vec::new())
        .await
        .expect("send");
    wait_for_turn(&manager, &thread_id).await;
    journal.fail_next_settlements(1);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    tokio::time::timeout(Duration::from_secs(10), async {
        while goal_prompts(&prompts, "Goal: ship it") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the goal's own turn started");
    let after = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(after.status, GoalStatus::Active);
    assert_eq!(after.halt, None);
    assert_eq!(after.turns, 0);
    gate.release();
}

/// Until the agent has the running turn's prompt. Before that a restart puts the
/// work back in the queue, with nothing to continue.
async fn prompt_taken(manager: &ThreadManager, thread_id: &ThreadId) {
    let handle = manager.inner.handle(thread_id).await.expect("thread");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waits = handle
                .lock()
                .await
                .meta
                .claimed
                .iter()
                .any(|claim| claim.state != crate::journal::QueuedClaimState::Delivered);
            if !waits {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the agent took the prompt");
}

/// Waits until the thread runs a turn.
async fn wait_for_turn(manager: &ThreadManager, thread_id: &ThreadId) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !manager.turn_in_flight(thread_id).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a turn started");
}

/// A Codex thread on a manual clock whose first turn completed, with the
/// prompts its harness was sent.
async fn clocked_codex(
    scripts: Vec<Vec<HarnessEvent>>,
    journal: Arc<dyn Journal>,
    clock: &Arc<ManualClock>,
) -> (
    ThreadManager,
    ThreadId,
    HostId,
    rein_harness::SentPrompts,
    broadcast::Receiver<WireEvent>,
    tempfile::TempDir,
) {
    let (harness, prompts) = FakeHarness::with_session_scripts(scripts)
        .with_kind(HarnessKind::Codex)
        .with_sent_prompts();
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let manager = open_test_manager_with_clock(
        harness,
        host.clone(),
        journal,
        Some(Arc::clone(clock) as Arc<dyn Clock>),
    )
    .await;
    let mut events = manager.subscribe();
    let mut request = new_thread(host.clone(), workspace.path(), "hello");
    request.harness = HarnessKind::Codex;
    let thread_id = manager
        .create_thread(request)
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    (manager, thread_id, host, prompts, events, workspace)
}

/// Gives a goal resume the tick spawned time to send, if it was going to.
async fn let_spawned_resumes_run() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// GPT P0 (round 2): clearing Claude's own goal while its turn runs sends
/// `/goal clear` to Claude exactly once, ahead of the message the person
/// queued. It is a command to the harness, not an obsolete goal prompt.
#[tokio::test]
async fn clearing_claudes_goal_mid_turn_reaches_claude_once_before_the_queue() {
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let (harness, prompts) = harness.with_sent_prompts();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    wait_for_prompts(&prompts, 2).await;
    assert_eq!(prompts.get()[1], "/goal ship it");
    setup
        .manager
        .send_message(&setup.thread_id, "B follow-up".into(), Vec::new())
        .await
        .expect("queue B");
    let before = prompts.get().len();

    setup
        .manager
        .thread_goal(&setup.thread_id, GoalCommand::Clear, Some(GoalDriver::Rein))
        .await
        .expect("clear");
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    wait_for_prompts(&prompts, before + 1).await;
    assert_eq!(
        prompts.get()[before],
        "/goal clear",
        "Claude never heard the clear: {:?}",
        prompts.get()
    );
    // The fake's gate never completes a turn after a Stop, so the clear's
    // turn is stopped and the person resumes B explicitly.
    stop_running_turn(&mut setup).await;
    resume_held_front(&setup, "B follow-up").await;
    wait_for_prompts(&prompts, before + 2).await;
    assert_eq!(prompts.get()[before + 1], "B follow-up");
    gate.release();
    assert_eq!(
        prompts
            .get()
            .iter()
            .filter(|prompt| *prompt == "/goal clear")
            .count(),
        1
    );
}

/// GPT P0 (round 2): a goal held on a wait is paused by the person's Stop
/// or Settle. Once the wait ends, no tick starts its next turn.
#[tokio::test]
async fn stopping_or_settling_a_held_goal_starts_no_turn() {
    for settle in [false, true] {
        let clock = Arc::new(ManualClock::new());
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let (manager, thread_id, _host, prompts, mut events, _workspace) = clocked_codex(
            vec![reply("hi"), reply("pushed the fix; CI is running")],
            journal,
            &clock,
        )
        .await;
        manager
            .mark_background_wait(&thread_id, &["ci".into()], true, None, Some(300))
            .await
            .expect("thread");
        manager
            .thread_goal(&thread_id, set("CI green"), Some(GoalDriver::Rein))
            .await
            .expect("set");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        assert_eq!(
            goal(&manager, &thread_id).await.map(|goal| goal.status),
            Some(GoalStatus::Active),
            "held"
        );

        if settle {
            manager.settle_thread(&thread_id).await.expect("settle");
        } else {
            manager.interrupt(&thread_id).await.expect("stop");
        }
        let paused = goal(&manager, &thread_id).await.expect("goal");
        assert_eq!(paused.status, GoalStatus::Paused, "settle {settle}");
        assert_eq!(
            paused.halt,
            Some(if settle {
                GoalHalt::Paused
            } else {
                GoalHalt::Interrupted
            }),
            "settle {settle}"
        );
        // Whatever still waited ends too.
        let _ = manager
            .mark_background_wait(&thread_id, &["ci".into()], false, None, None)
            .await;
        for _ in 0..4 {
            manager.inner.tick().await;
            clock.advance(chrono::Duration::seconds(10));
        }
        manager.inner.tick().await;
        let_spawned_resumes_run().await;
        assert!(!manager.turn_in_flight(&thread_id).await, "settle {settle}");
        assert_eq!(
            goal_prompts(&prompts, "Continue working toward the goal"),
            0,
            "a paid turn started after the person's {}",
            if settle { "Settle" } else { "Stop" }
        );
        manager.shutdown().await;
    }
}

#[derive(Default)]
struct AlertRecorder {
    sent: std::sync::Mutex<Vec<rein_protocol::AgentAlertState>>,
}

#[async_trait::async_trait]
impl crate::alerts::ActivityPublisher for AlertRecorder {
    fn send(
        &self,
        activity: rein_protocol::AgentActivity,
        _session: Option<&crate::remote::SessionIdentity>,
    ) -> Option<tokio::sync::oneshot::Receiver<()>> {
        self.sent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(activity.state);
        let (done, receipt) = tokio::sync::oneshot::channel();
        let _ = done.send(());
        Some(receipt)
    }
}

/// GPT P1 (round 2): between a held goal's wait expiring and its next turn
/// starting, the thread reads as working, and the phone hears "finished"
/// once: when the goal is met, not when the wait ended.
#[tokio::test]
async fn a_held_goal_reads_as_working_until_its_next_turn_and_alerts_once() {
    use rein_protocol::AgentAlertState;

    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (manager, thread_id, _host, prompts, mut events, _workspace) = clocked_codex(
        vec![
            reply("hi"),
            reply("pushed the fix; CI is running"),
            reply("CI is green\nGOAL MET"),
        ],
        journal,
        &clock,
    )
    .await;
    let recorder = Arc::new(AlertRecorder::default());
    let alerts = Arc::new(crate::alerts::AgentAlertService::new(
        Arc::new(crate::alerts::AgentAlertSettingsStore::in_memory()),
        Some(Arc::new(manager.clone()) as Arc<dyn crate::alerts::ThreadLookup>),
        Arc::clone(&recorder) as Arc<dyn crate::alerts::ActivityPublisher>,
        None,
    ));
    alerts.set_enabled(true).await.expect("alerts on");
    alerts.start().await;

    manager
        .mark_background_wait(&thread_id, &["ci".into()], true, None, Some(1))
        .await
        .expect("thread");
    manager
        .thread_goal(&thread_id, set("CI green"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    // The mark expires. Through the grace and past the working exit grace,
    // the thread still reads as working: its goal's next turn is coming.
    clock.advance(chrono::Duration::seconds(61));
    manager.inner.tick().await;
    for _ in 0..2 {
        let summary = manager.thread_summary(&thread_id).await.expect("summary");
        assert!(
            summary.lifecycle.working,
            "the thread read as finished before the goal's next turn"
        );
        clock.advance(chrono::Duration::seconds(3));
        manager.inner.tick().await;
    }
    let continues = completions_until_goal_ends(&manager, &thread_id, &mut events).await;
    assert_eq!(continues, vec![false]);
    let met = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(
        goal_prompts(&prompts, "Continue working toward the goal"),
        1
    );

    let finished = || {
        recorder
            .sent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|state| **state == AgentAlertState::Completed)
            .count()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while finished() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the goal's end alerted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = recorder
        .sent
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(finished(), 1, "the phone heard finished early: {sent:?}");
    assert_eq!(sent.last(), Some(&AgentAlertState::Completed));
    manager.shutdown().await;
}

/// GPT P1 (round 2): clearing a met goal leaves alone a usage-limit resume
/// that a later ordinary message armed. It is not the goal's.
#[tokio::test]
async fn clearing_a_met_goal_leaves_a_later_messages_resume_armed() {
    let reset_at = Utc::now() + chrono::Duration::hours(2);
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        reply("shipped\nGOAL MET"),
        vec![
            text("halfway"),
            HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            completed(TurnStatus::TokenLimit),
        ],
    ]);
    let mut setup = thread_on(harness).await;
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    setup.manager.set_meter(Arc::clone(&meter));
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    assert_eq!(
        goal(&setup.manager, &setup.thread_id)
            .await
            .map(|goal| goal.status),
        Some(GoalStatus::Met)
    );
    setup
        .manager
        .send_message(&setup.thread_id, "now the docs".into(), Vec::new())
        .await
        .expect("send");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::TokenLimit
    );
    assert!(armed(&meter, &setup.thread_id).await, "the limit armed");

    setup
        .manager
        .thread_goal(&setup.thread_id, GoalCommand::Clear, Some(GoalDriver::Rein))
        .await
        .expect("clear");
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    assert!(
        armed(&meter, &setup.thread_id).await,
        "clearing the met goal cancelled the message's resume"
    );
}

/// GPT P1 (round 2): Claude keeps its own goal when the person stops its
/// turn. Moving the thread to Codex retires that driver: the goal pauses for
/// the person, and a Codex reply never marks it met, not even one that ends
/// on the met line.
///
/// Codex answers only once the prompt is written, as a real provider does
/// (see [`codex_that_answers_its_prompt`]).
#[tokio::test]
async fn a_harness_switch_retires_claudes_goal_driver() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    // The person stopped the goal's turn: Claude reports it interrupted.
    let claude = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![text("working on it"), completed(TurnStatus::Interrupted)],
    ]);
    let (codex, codex_prompts) = codex_that_answers_its_prompt();
    let manager = ThreadManager::open(
        Arc::new(SqliteJournal::in_memory().await.expect("journal")) as Arc<dyn Journal>,
        Arc::new(StaticHarnessCatalog::with(Arc::new(claude)).and(Arc::new(codex))),
        host.clone(),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Interrupted);
    assert_eq!(
        goal(&manager, &thread_id).await.map(|goal| goal.status),
        Some(GoalStatus::Active),
        "Claude keeps its goal across a stopped turn"
    );

    manager
        .switch_thread_harness(&thread_id, super::switch_request(HarnessKind::Codex))
        .await
        .expect("switch");
    let moved = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(moved.status, GoalStatus::Paused);
    assert_eq!(moved.halt, Some(GoalHalt::HarnessSwitched));
    assert_eq!(moved.driver, GoalDriver::Rein);

    // Codex echoes the request, so its reply ends on the met line.
    manager
        .send_message(
            &thread_id,
            format!("what's the weather?\n{}", crate::goals::MET_LINE),
            Vec::new(),
        )
        .await
        .expect("send");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let sent = codex_prompts.get();
    assert_eq!(sent.len(), 1, "Codex got one prompt: {sent:?}");
    assert!(
        sent[0].ends_with(&format!("\n{}", crate::goals::MET_LINE)),
        "Codex's reply does not end on the met line: {sent:?}"
    );
    let after = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(after.status, GoalStatus::Paused, "Codex's reply met it");
    manager.shutdown().await;
}

/// GPT P2 (round 2): an error the harness reports mid-turn is its own
/// commit. The turn that then ends normally still does not go on with the
/// goal: it pauses as failed.
#[tokio::test]
async fn an_error_before_the_turn_ends_pauses_the_goal() {
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            text("tried the build"),
            HarnessEvent::Error {
                message: "the model stream broke".into(),
                retryable: false,
            },
            completed(TurnStatus::Completed),
        ],
        reply("more work"),
    ])
    .with_sent_prompts();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    let continues =
        completions_until_goal_ends(&setup.manager, &setup.thread_id, &mut setup.events).await;
    assert_eq!(continues, vec![false]);
    let paused = goal(&setup.manager, &setup.thread_id).await.expect("goal");
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.halt, Some(GoalHalt::Failed));
    assert_eq!(
        goal_prompts(&prompts, "Continue working toward the goal"),
        0
    );
}

/// Opus P2 (round 2): a goal held on a pull request watch a restart keeps
/// is not paused as "rein restarted". It still waits, and goes on once the
/// watch ends.
#[tokio::test]
async fn a_goal_held_on_a_watch_across_a_restart_goes_on_once_it_ends() {
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let links = Arc::new(super::lifecycle::TestLinks::default());
    let (manager, thread_id, host, _prompts, mut events, _workspace) = clocked_codex(
        vec![reply("hi"), reply("pushed; watching the pull request")],
        Arc::clone(&journal),
        &clock,
    )
    .await;
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    links.watch(&thread_id);
    manager
        .thread_goal(&thread_id, set("PR merged"), Some(GoalDriver::Rein))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert_eq!(goal(&manager, &thread_id).await.expect("goal").turns, 0);
    manager.shutdown().await;
    drop(manager);

    let (harness, prompts) = FakeHarness::with_session_scripts(vec![reply("merged\nGOAL MET")])
        .with_kind(HarnessKind::Codex)
        .with_sent_prompts();
    let reopened = open_test_manager_with_clock(
        harness,
        host,
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    reopened.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = reopened.subscribe();
    reopened.inner.tick().await;
    let kept = goal(&reopened, &thread_id).await.expect("goal");
    assert_eq!(kept.status, GoalStatus::Active, "paused over a kept watch");
    assert_eq!(kept.halt, None);

    // CI finished: the watch ends, and the goal goes on once.
    links.unwatch(&thread_id);
    reopened.inner.tick().await;
    clock.advance(chrono::Duration::seconds(10));
    reopened.inner.tick().await;
    let continues = completions_until_goal_ends(&reopened, &thread_id, &mut events).await;
    assert_eq!(continues, vec![false]);
    assert_eq!(
        goal(&reopened, &thread_id).await.map(|goal| goal.status),
        Some(GoalStatus::Met)
    );
    assert_eq!(
        goal_prompts(&prompts, "Continue working toward the goal"),
        1
    );
    reopened.shutdown().await;
}

/// GPT P0 (round 3): the person's Stop on a goal whose turn ended on a usage
/// limit, with no turn running, pauses the goal through the same halt as
/// `/goal pause`. The resume armed for it is cancelled, so neither the reset
/// nor a restart starts a paid turn.
#[tokio::test]
async fn stopping_a_limited_goal_cancels_its_armed_resume_across_a_restart() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    let (manager, thread_id, host, _workspace) =
        limited_goal(Arc::clone(&journal), Arc::clone(&meter)).await;
    assert!(armed(&meter, &thread_id).await, "the limit armed a resume");
    assert!(!manager.turn_in_flight(&thread_id).await);

    manager.interrupt(&thread_id).await.expect("stop");
    let paused = goal(&manager, &thread_id).await.expect("goal");
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.halt, Some(GoalHalt::Interrupted));
    assert!(
        !armed(&meter, &thread_id).await,
        "Stop left the goal's resume armed"
    );
    // The reset passes: nothing is left to fire.
    assert!(manager.resume_now(&thread_id).await.is_err());
    assert!(!manager.turn_in_flight(&thread_id).await);
    manager.shutdown().await;
    drop(manager);

    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    reopened.set_meter(Arc::clone(&meter));
    assert!(!armed(&meter, &thread_id).await);
    assert!(reopened.resume_now(&thread_id).await.is_err());
    assert!(!reopened.turn_in_flight(&thread_id).await);
    assert_eq!(
        goal(&reopened, &thread_id).await.map(|goal| goal.status),
        Some(GoalStatus::Paused)
    );
    reopened.shutdown().await;
}

/// GPT P1 (round 3): clearing a Claude goal that is no longer the work under
/// way leaves alone a usage-limit resume a later message armed. A goal
/// Claude dropped after an error needs no clear at all. One Claude paused for
/// the person still holds it, so its clear waits in the queue for the next
/// turn instead of going through the send that would cancel the resume.
///
/// GPT P1 (round 4): that waiting clear reaches Claude before anything else
/// starts on the thread. Resume now delivers the clear and then the resume
/// prompt. A new goal set before the reset starts the clear first. If the
/// person stops that clear and resumes with Send now, the new goal stays
/// active in rein and is the last goal command Claude heard.
#[tokio::test]
async fn clearing_an_inactive_claude_goal_leaves_a_later_messages_resume_armed() {
    #[derive(Debug, Clone, Copy)]
    enum Then {
        Nothing,
        ResumeNow,
        SetThenStop,
    }
    let cases = [
        (
            GoalHalt::Blocked,
            NativeGoalReport::Paused {
                reason: Some("needs an API key".into()),
            },
            Then::ResumeNow,
        ),
        (
            GoalHalt::Blocked,
            NativeGoalReport::Paused {
                reason: Some("needs an API key".into()),
            },
            Then::SetThenStop,
        ),
        (
            GoalHalt::HarnessError,
            NativeGoalReport::Dropped {
                message: "Goal cleared after an unrecoverable error (billing)".into(),
            },
            Then::Nothing,
        ),
    ];
    for (halt, report, then) in cases {
        let reset_at = Utc::now() + chrono::Duration::hours(2);
        let mut scripts = vec![
            reply("hi"),
            vec![
                HarnessEvent::Goal {
                    report: NativeGoalReport::Set {
                        objective: "ship it".into(),
                    },
                },
                HarnessEvent::Goal { report },
                text("stuck"),
                completed(TurnStatus::Completed),
            ],
            vec![
                text("halfway"),
                HarnessEvent::LimitHit {
                    reset_at: Some(reset_at),
                    auto_resume: true,
                },
                completed(TurnStatus::TokenLimit),
            ],
        ];
        match then {
            Then::Nothing => {}
            Then::ResumeNow => scripts.extend([
                vec![
                    HarnessEvent::Goal {
                        report: NativeGoalReport::Cleared,
                    },
                    completed(TurnStatus::Completed),
                ],
                reply("docs done"),
            ]),
            Then::SetThenStop => scripts.extend([
                // The clear's turn runs until the person stops it.
                vec![text("clearing")],
                // The new goal's turn: Claude takes it and keeps working.
                vec![
                    HarnessEvent::Goal {
                        report: NativeGoalReport::Set {
                            objective: "ship v2".into(),
                        },
                    },
                    text("on v2"),
                ],
            ]),
        }
        let (harness, prompts) = FakeHarness::with_session_scripts(scripts).with_sent_prompts();
        let mut setup = thread_on(harness).await;
        let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
        setup.manager.set_meter(Arc::clone(&meter));
        setup
            .manager
            .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Harness))
            .await
            .expect("set");
        assert_eq!(
            next_turn_status(&mut setup.events).await,
            TurnStatus::Completed
        );
        let stopped = goal(&setup.manager, &setup.thread_id).await.expect("goal");
        assert_eq!(stopped.status, GoalStatus::Stopped);
        assert_eq!(stopped.halt, Some(halt));
        setup
            .manager
            .send_message(&setup.thread_id, "now the docs".into(), Vec::new())
            .await
            .expect("send");
        assert_eq!(
            next_turn_status(&mut setup.events).await,
            TurnStatus::TokenLimit
        );
        assert!(armed(&meter, &setup.thread_id).await, "the limit armed");

        setup
            .manager
            .thread_goal(
                &setup.thread_id,
                GoalCommand::Clear,
                Some(GoalDriver::Harness),
            )
            .await
            .expect("clear");
        assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
        assert!(
            armed(&meter, &setup.thread_id).await,
            "clearing the {halt:?} goal cancelled the message's resume"
        );
        assert!(!setup.manager.turn_in_flight(&setup.thread_id).await);
        // The clear waits in the goal-control slot, never in the queue
        // (round 5).
        assert!(
            queued_texts(&setup.manager, &setup.thread_id)
                .await
                .is_empty(),
            "{halt:?}"
        );
        let expected: &[&str] = match halt {
            GoalHalt::Blocked => &["/goal clear"],
            _ => &[],
        };
        assert_eq!(
            waiting_controls(&setup.manager, &setup.thread_id).await,
            expected,
            "{halt:?}"
        );
        assert!(!prompts.get().iter().any(|prompt| prompt == "/goal clear"));
        let before = prompts.get().len();

        match then {
            Then::Nothing => {}
            Then::ResumeNow => {
                let resume = meter
                    .schedules()
                    .await
                    .expect("schedules")
                    .into_iter()
                    .find(|schedule| schedule.thread_id == setup.thread_id)
                    .expect("the message's resume")
                    .prompt;
                setup
                    .manager
                    .resume_now(&setup.thread_id)
                    .await
                    .expect("resume now");
                for _ in 0..2 {
                    assert_eq!(
                        next_turn_status(&mut setup.events).await,
                        TurnStatus::Completed
                    );
                }
                assert_eq!(
                    prompts.get()[before..],
                    ["/goal clear".to_owned(), resume],
                    "the resume ran before Claude heard the clear"
                );
                assert!(!armed(&meter, &setup.thread_id).await);
                assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
            }
            Then::SetThenStop => {
                setup
                    .manager
                    .thread_goal(&setup.thread_id, set("ship v2"), Some(GoalDriver::Harness))
                    .await
                    .expect("set the new goal");
                wait_for_prompts(&prompts, before + 1).await;
                stop_running_turn(&mut setup).await;
                resume_held_front(&setup, "/goal ship v2").await;
                wait_for_prompts(&prompts, before + 2).await;
                assert_eq!(
                    prompts.get()[before..],
                    ["/goal clear", "/goal ship v2"],
                    "the old clear reached Claude after the new goal"
                );
                let now = goal(&setup.manager, &setup.thread_id)
                    .await
                    .expect("the new goal");
                assert_eq!(now.objective, "ship v2");
                assert_eq!(now.status, GoalStatus::Active);
                assert!(
                    setup
                        .manager
                        .thread_queue(&setup.thread_id, 0)
                        .await
                        .expect("queue")
                        .queued
                        .is_empty(),
                    "a command is still queued behind the new goal"
                );
            }
        }
        setup.manager.shutdown().await;
    }
}

/// GPT P1 (round 3): Claude's answer to a clear is tied to the goal the
/// clear was for. Clear a stopped Claude goal during an ordinary turn, queue
/// a follow-up, then set a new goal while that turn runs: Claude's "Goal
/// cleared", read by the real parser, leaves the new goal, and its prompt
/// runs before the follow-up.
#[tokio::test]
async fn claudes_clear_answer_never_erases_the_goal_that_replaced_it() {
    clear_answered_while_a_new_goal_waits(false).await;
}

/// The same, with the clear's turn settled in the window after its write's
/// acceptance released Claude's answer and before the write itself went on.
/// The harness took the clear, so it is not put back in the goal-control
/// slot to run again, and the new goal's prompt and the follow-up still
/// start: a clear sent back there was held out of that settlement's
/// promotion and left both waiting on an idle thread.
#[tokio::test]
async fn a_clear_answered_before_its_write_returns_still_starts_what_waits() {
    clear_answered_while_a_new_goal_waits(true).await;
}

/// Clears a stopped Claude goal during an ordinary turn, queues a follow-up
/// and sets a new goal while that turn runs, then checks Claude's "Goal
/// cleared" leaves the new goal and its prompt runs before the follow-up.
/// `hold_clear_write` settles the clear's turn while its write is held just
/// after the harness accepted it.
async fn clear_answered_while_a_new_goal_waits(hold_clear_write: bool) {
    let mut parser = rein_harness::ClaudeStreamParser::new();
    parser.note_prompt_sent();
    let cleared: Vec<HarnessEvent> = parser
        .push_line(
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"Goal cleared: ship it"}]},"parent_tool_use_id":null}"#,
        )
        .into_iter()
        .filter(|event| matches!(event, HarnessEvent::Goal { .. }))
        .collect();
    assert_eq!(
        cleared,
        vec![HarnessEvent::Goal {
            report: NativeGoalReport::Cleared
        }]
    );
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            HarnessEvent::Goal {
                report: NativeGoalReport::Paused {
                    reason: Some("needs an API key".into()),
                },
            },
            text("blocked"),
            completed(TurnStatus::Completed),
        ],
        // The ordinary turn runs until the new goal stops it.
        vec![text("working on A")],
        // The clear's turn: Claude answers it.
        [cleared, vec![completed(TurnStatus::Completed)]].concat(),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship v2".into(),
                },
            },
            text("on it"),
            completed(TurnStatus::Completed),
        ],
        reply("B done"),
    ])
    .with_sent_prompts();
    let mut setup = thread_on(harness).await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );
    assert_eq!(
        goal(&setup.manager, &setup.thread_id)
            .await
            .map(|goal| goal.status),
        Some(GoalStatus::Stopped)
    );
    setup
        .manager
        .send_message(&setup.thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    wait_for_prompts(&prompts, 3).await;

    setup
        .manager
        .thread_goal(
            &setup.thread_id,
            GoalCommand::Clear,
            Some(GoalDriver::Harness),
        )
        .await
        .expect("clear");
    setup
        .manager
        .send_message(&setup.thread_id, "B follow-up".into(), Vec::new())
        .await
        .expect("queue B");
    let pause = hold_clear_write.then(|| {
        let pause = Arc::new(crate::threads::AcceptedPause {
            prompt: "/goal clear".into(),
            ..Default::default()
        });
        *setup
            .manager
            .inner
            .accepted_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    });
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship v2"), Some(GoalDriver::Harness))
        .await
        .expect("set the new goal");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
    if let Some(pause) = pause {
        tokio::time::timeout(Duration::from_secs(10), pause.released.notified())
            .await
            .expect("the clear's write was accepted");
        // Claude's answer settles the clear's turn while its write waits.
        assert_eq!(
            next_turn_status(&mut setup.events).await,
            TurnStatus::Completed
        );
        assert!(
            waiting_controls(&setup.manager, &setup.thread_id)
                .await
                .is_empty(),
            "the clear Claude answered went back to the slot to run again"
        );
        pause.resume.notify_one();
    }
    wait_for_prompts(&prompts, 6).await;
    assert_eq!(
        prompts.get()[3..6],
        ["/goal clear", "/goal ship v2", "B follow-up"],
        "the clear's answer dropped the new goal's prompt"
    );
    let now = goal(&setup.manager, &setup.thread_id)
        .await
        .expect("the new goal survived the clear's answer");
    assert_eq!(now.objective, "ship v2");
}

/// The commands waiting in the thread's goal-control slot (ADR-144).
async fn waiting_controls(manager: &ThreadManager, thread_id: &ThreadId) -> Vec<String> {
    let handle = manager.inner.handle(thread_id).await.expect("thread");
    let record = handle.lock().await;
    record
        .meta
        .goal_controls
        .iter()
        .map(|control| control.message.text.clone())
        .collect()
}

/// The texts in the thread's queue, in order.
async fn queued_texts(manager: &ThreadManager, thread_id: &ThreadId) -> Vec<String> {
    manager
        .thread_queue(thread_id, 0)
        .await
        .expect("queue")
        .queued
        .into_iter()
        .map(|message| message.text)
        .collect()
}

/// Waits until the running turn's prompt was taken by the harness, so a
/// Stop never races its write.
async fn wait_for_accepted(manager: &ThreadManager, thread_id: &ThreadId) {
    let handle = manager.inner.handle(thread_id).await.expect("thread");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let accepted = handle
                .lock()
                .await
                .active
                .as_ref()
                .is_some_and(|active| active.dispatch.write_accepted());
            if accepted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the running turn's prompt reached the harness");
}

/// Stops the running turn once its prompt reached the harness.
async fn stop_running_turn(setup: &mut Setup) {
    wait_for_accepted(&setup.manager, &setup.thread_id).await;
    setup
        .manager
        .interrupt(&setup.thread_id)
        .await
        .expect("stop");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Interrupted
    );
}

/// A user Stop holds even a replacement goal's queued prompt. Check the
/// order before Send now, which could otherwise hide an ordering error.
async fn resume_held_front(setup: &Setup, expected: &str) {
    let summary = setup
        .manager
        .thread_summary(&setup.thread_id)
        .await
        .unwrap();
    assert!(summary.active_turn_id.is_none());
    assert!(summary.turn_controls.unwrap().queue_held);
    let page = setup
        .manager
        .thread_queue(&setup.thread_id, 0)
        .await
        .unwrap();
    let first = page.queued.first().expect("held queue");
    assert_eq!(first.text, expected);
    setup
        .manager
        .queue_message(
            &setup.thread_id,
            &first.message_id,
            QueueAction::SendNow { turn_id: None },
        )
        .await
        .expect("resume the held queue");
}

/// GPT's round 5 setup: Claude's goal stopped (blocked), then a message ran
/// into a usage limit with a resume armed and, when `follow_up`, "B
/// follow-up" queued behind it. Clearing the stopped goal then leaves
/// `/goal clear` waiting in the goal-control slot, not the queue, because
/// the resume belongs to the message. `then` are the scripts of the turns
/// after that.
async fn limited_with_a_waiting_clear(
    follow_up: bool,
    then: Vec<Vec<HarnessEvent>>,
) -> (
    Setup,
    rein_harness::SentPrompts,
    Arc<rein_meter::MeterHub>,
    usize,
) {
    let reset_at = Utc::now() + chrono::Duration::hours(2);
    let mut scripts = vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            HarnessEvent::Goal {
                report: NativeGoalReport::Paused {
                    reason: Some("needs an API key".into()),
                },
            },
            text("stuck"),
            completed(TurnStatus::Completed),
        ],
        vec![
            text("halfway"),
            HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            completed(TurnStatus::TokenLimit),
        ],
    ];
    scripts.extend(then);
    // The third prompt (the message the limit stops) waits in its write, so
    // the follow-up queues behind it deterministically.
    let (harness, gate) = FakeHarness::with_session_scripts(scripts).with_send_gate_after(2);
    let (harness, prompts) = harness.with_sent_prompts();
    let mut setup = thread_on(harness).await;
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    setup.manager.set_meter(Arc::clone(&meter));
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );
    setup
        .manager
        .send_message(&setup.thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    wait_for_prompts(&prompts, 3).await;
    if follow_up {
        setup
            .manager
            .send_message(&setup.thread_id, "B follow-up".into(), Vec::new())
            .await
            .expect("queue B");
    }
    gate.release();
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::TokenLimit
    );
    assert!(armed(&meter, &setup.thread_id).await, "the limit armed");
    setup
        .manager
        .thread_goal(
            &setup.thread_id,
            GoalCommand::Clear,
            Some(GoalDriver::Harness),
        )
        .await
        .expect("clear");
    assert_eq!(goal(&setup.manager, &setup.thread_id).await, None);
    assert!(
        armed(&meter, &setup.thread_id).await,
        "the message's resume"
    );
    assert_eq!(
        waiting_controls(&setup.manager, &setup.thread_id).await,
        ["/goal clear"]
    );
    let expected: &[&str] = if follow_up { &["B follow-up"] } else { &[] };
    assert_eq!(
        queued_texts(&setup.manager, &setup.thread_id).await,
        expected
    );
    let before = prompts.get().len();
    assert_eq!(before, 3, "{:?}", prompts.get());
    (setup, prompts, meter, before)
}

/// GPT P1 (round 5): queue edits never put work ahead of a waiting clear.
/// With a resume armed and a follow-up queued, the person clears Claude's
/// stopped goal, moves the follow-up up, and sets a new goal. The gate runs
/// the clear first, then the new goal's prompt, then the follow-up, and the
/// person stopping the first two never lets the stale clear reach Claude
/// after the new goal.
#[tokio::test]
async fn a_moved_follow_up_and_a_new_goal_never_run_ahead_of_a_waiting_clear() {
    let (mut setup, prompts, _meter, before) = limited_with_a_waiting_clear(
        true,
        vec![
            // The clear's turn runs until the person stops it.
            vec![text("clearing")],
            // The new goal's turn: Claude takes it and keeps working.
            vec![
                HarnessEvent::Goal {
                    report: NativeGoalReport::Set {
                        objective: "ship v2".into(),
                    },
                },
                text("on v2"),
            ],
            reply("B done"),
        ],
    )
    .await;
    let follow_up = setup
        .manager
        .thread_queue(&setup.thread_id, 0)
        .await
        .expect("queue")
        .queued[0]
        .message_id
        .clone();
    setup
        .manager
        .queue_message(
            &setup.thread_id,
            &follow_up,
            QueueAction::Move {
                direction: QueueDirection::Up,
            },
        )
        .await
        .expect("move up");
    assert_eq!(
        waiting_controls(&setup.manager, &setup.thread_id).await,
        ["/goal clear"],
        "a queue edit touched the waiting clear"
    );

    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship v2"), Some(GoalDriver::Harness))
        .await
        .expect("set the new goal");
    wait_for_prompts(&prompts, before + 1).await;
    assert_eq!(prompts.get()[before], "/goal clear");
    stop_running_turn(&mut setup).await;
    resume_held_front(&setup, "/goal ship v2").await;
    wait_for_prompts(&prompts, before + 2).await;
    stop_running_turn(&mut setup).await;
    resume_held_front(&setup, "B follow-up").await;
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );
    assert_eq!(
        prompts.get()[before..],
        ["/goal clear", "/goal ship v2", "B follow-up"],
        "the stale clear reached Claude after the new goal"
    );
    assert_eq!(
        goal(&setup.manager, &setup.thread_id)
            .await
            .expect("the new goal")
            .objective,
        "ship v2"
    );
    assert!(
        waiting_controls(&setup.manager, &setup.thread_id)
            .await
            .is_empty()
    );
    setup.manager.shutdown().await;
}

/// GPT P1 (round 5): Send now on the follow-up, with a clear waiting and
/// the resume armed, starts the clear first and the follow-up right after.
#[tokio::test]
async fn send_now_runs_a_waiting_clear_first() {
    let (mut setup, prompts, meter, before) = limited_with_a_waiting_clear(
        true,
        vec![
            vec![
                HarnessEvent::Goal {
                    report: NativeGoalReport::Cleared,
                },
                completed(TurnStatus::Completed),
            ],
            reply("B done"),
        ],
    )
    .await;
    let follow_up = setup
        .manager
        .thread_queue(&setup.thread_id, 0)
        .await
        .expect("queue")
        .queued[0]
        .message_id
        .clone();
    setup
        .manager
        .queue_message(
            &setup.thread_id,
            &follow_up,
            QueueAction::SendNow { turn_id: None },
        )
        .await
        .expect("send now");
    for _ in 0..2 {
        assert_eq!(
            next_turn_status(&mut setup.events).await,
            TurnStatus::Completed
        );
    }
    assert_eq!(
        prompts.get()[before..],
        ["/goal clear", "B follow-up"],
        "Send now ran ahead of the waiting clear"
    );
    assert!(!armed(&meter, &setup.thread_id).await);
    assert!(
        waiting_controls(&setup.manager, &setup.thread_id)
            .await
            .is_empty()
    );
    setup.manager.shutdown().await;
}

/// GPT P1 (round 5): a successful clear's turn that leads straight into the
/// new goal's prompt is not the end of the work. Its completion says the
/// work goes on, so the phone hears no "Finished" until the new goal's
/// turn ends.
#[tokio::test]
async fn a_clear_that_leads_into_a_new_goal_is_not_a_finish() {
    let (mut setup, prompts, _meter, before) = limited_with_a_waiting_clear(
        false,
        vec![
            vec![
                HarnessEvent::Goal {
                    report: NativeGoalReport::Cleared,
                },
                completed(TurnStatus::Completed),
            ],
            vec![
                HarnessEvent::Goal {
                    report: NativeGoalReport::Set {
                        objective: "ship v2".into(),
                    },
                },
                text("shipped v2"),
                completed(TurnStatus::Completed),
            ],
        ],
    )
    .await;
    setup
        .manager
        .thread_goal(&setup.thread_id, set("ship v2"), Some(GoalDriver::Harness))
        .await
        .expect("set the new goal");
    let mut completions = Vec::new();
    while completions.len() < 2 {
        if let Event::TurnCompleted {
            status,
            goal_continues,
            ..
        } = next_event(&mut setup.events).await.event
        {
            completions.push((status, goal_continues));
        }
    }
    assert_eq!(prompts.get()[before..], ["/goal clear", "/goal ship v2"]);
    assert_eq!(
        completions,
        [
            // The clear's turn: the new goal's prompt starts right after it.
            (TurnStatus::Completed, true),
            // The new goal's turn is the real finish.
            (TurnStatus::Completed, false),
        ],
        "the clear's turn alerted as a finish"
    );
    setup.manager.shutdown().await;
}

/// GPT P1 (round 5): restart Continue never runs ahead of a waiting clear.
/// A clear issued while a turn runs waits in the journaled goal-control slot
/// across the restart; Continue starts it first and continues right after.
#[tokio::test]
async fn restart_continue_runs_a_waiting_clear_first() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            HarnessEvent::Goal {
                report: NativeGoalReport::Paused {
                    reason: Some("needs an API key".into()),
                },
            },
            text("stuck"),
            completed(TurnStatus::Completed),
        ],
        // The long task runs until the restart cuts it short.
        vec![text("working on A")],
    ]);
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    wait_for_prompts(&prompts, 3).await;
    wait_for_accepted(&manager, &thread_id).await;
    manager
        .thread_goal(&thread_id, GoalCommand::Clear, Some(GoalDriver::Harness))
        .await
        .expect("clear");
    assert_eq!(
        waiting_controls(&manager, &thread_id).await,
        ["/goal clear"]
    );
    manager.shutdown().await;
    drop(manager);

    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Cleared,
            },
            completed(TurnStatus::Completed),
        ],
        reply("carried on"),
    ])
    .with_sent_prompts();
    let reopened = open_test_manager_with_journal(harness, host, Arc::clone(&journal)).await;
    assert_eq!(
        waiting_controls(&reopened, &thread_id).await,
        ["/goal clear"],
        "the waiting clear did not survive the restart"
    );
    let cut = {
        let handle = reopened.inner.handle(&thread_id).await.expect("thread");
        let record = handle.lock().await;
        record
            .meta
            .restart
            .interrupted
            .as_ref()
            .expect("the restart marked the turn")
            .turn_id
            .clone()
    };
    let mut events = reopened.subscribe();
    reopened
        .continue_thread(&thread_id, &cut)
        .await
        .expect("continue");
    for _ in 0..2 {
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    }
    let sent = prompts.get();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(
        sent[0], "/goal clear",
        "Continue ran ahead of the waiting clear"
    );
    assert!(sent[1].contains(RESTART_CONTINUE_PROMPT), "{sent:?}");
    assert!(waiting_controls(&reopened, &thread_id).await.is_empty());
    reopened.shutdown().await;
}

/// GPT P1 (round 6): a harness switch retires the old harness's waiting
/// goal commands. Clear Claude's stopped goal while a later message's
/// resume is armed, cancel that resume, then move the thread to Codex: the
/// next send gives Codex only the person's request, never `/goal clear`.
#[tokio::test]
async fn a_harness_switch_retires_a_waiting_clear() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let reset_at = Utc::now() + chrono::Duration::hours(2);
    let (claude, claude_prompts) = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            HarnessEvent::Goal {
                report: NativeGoalReport::Paused {
                    reason: Some("needs an API key".into()),
                },
            },
            text("stuck"),
            completed(TurnStatus::Completed),
        ],
        vec![
            text("halfway"),
            HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            completed(TurnStatus::TokenLimit),
        ],
    ])
    .with_sent_prompts();
    let (codex, codex_prompts) = codex_that_answers_its_prompt();
    let manager = ThreadManager::open(
        Arc::new(SqliteJournal::in_memory().await.expect("journal")) as Arc<dyn Journal>,
        Arc::new(StaticHarnessCatalog::with(Arc::new(claude)).and(Arc::new(codex))),
        host.clone(),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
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
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::TokenLimit);
    assert!(armed(&meter, &thread_id).await, "the limit armed");
    manager
        .thread_goal(&thread_id, GoalCommand::Clear, Some(GoalDriver::Harness))
        .await
        .expect("clear");
    assert_eq!(
        waiting_controls(&manager, &thread_id).await,
        ["/goal clear"]
    );
    manager
        .cancel_resume(&thread_id)
        .await
        .expect("cancel the resume");
    assert!(!armed(&meter, &thread_id).await);

    manager
        .switch_thread_harness(&thread_id, super::switch_request(HarnessKind::Codex))
        .await
        .expect("switch");
    assert!(
        waiting_controls(&manager, &thread_id).await.is_empty(),
        "Claude's clear outlived the switch"
    );
    manager
        .send_message(&thread_id, "what's the weather?".into(), Vec::new())
        .await
        .expect("send");
    // The request each Codex turn opened with, in order.
    let mut requests = Vec::new();
    loop {
        let wire = next_event(&mut events).await;
        match wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        role: MessageRole::User,
                        text,
                        ..
                    },
                ..
            } => requests.push(text),
            Event::TurnCompleted { status, .. } => {
                assert_eq!(status, TurnStatus::Completed);
                break;
            }
            _ => {}
        }
    }
    let_spawned_resumes_run().await;
    assert_eq!(
        requests,
        ["what's the weather?"],
        "Codex was given Claude's clear as the request"
    );
    let sent = codex_prompts.get();
    assert_eq!(sent.len(), 1, "Codex got one prompt: {sent:?}");
    assert!(
        sent[0].ends_with("what's the weather?") && !sent[0].contains("/goal clear"),
        "Codex was sent Claude's clear: {sent:?}"
    );
    assert!(!manager.turn_in_flight(&thread_id).await);
    assert!(queued_texts(&manager, &thread_id).await.is_empty());
    assert!(
        !claude_prompts
            .get()
            .iter()
            .any(|prompt| prompt == "/goal clear")
    );
    manager.shutdown().await;
}

/// GPT P1 (round 6): a waiting clear whose session never started goes back
/// to its slot. Continue starts the clear first; the agent fails to start,
/// so Claude never heard it. Nothing runs Continue on its own past it, and
/// the person's retry sends `/goal clear` and then Continue's prompt.
#[tokio::test]
async fn a_clear_whose_session_failed_to_start_runs_before_continue() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_goals");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let harness = FakeHarness::with_session_scripts(vec![
        reply("hi"),
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Set {
                    objective: "ship it".into(),
                },
            },
            HarnessEvent::Goal {
                report: NativeGoalReport::Paused {
                    reason: Some("needs an API key".into()),
                },
            },
            text("stuck"),
            completed(TurnStatus::Completed),
        ],
        // The long task runs until the restart cuts it short.
        vec![text("working on A")],
    ]);
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hello"))
        .await
        .expect("create")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .thread_goal(&thread_id, set("ship it"), Some(GoalDriver::Harness))
        .await
        .expect("set");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&thread_id, "A long task".into(), Vec::new())
        .await
        .expect("send A");
    wait_for_prompts(&prompts, 3).await;
    wait_for_accepted(&manager, &thread_id).await;
    manager
        .thread_goal(&thread_id, GoalCommand::Clear, Some(GoalDriver::Harness))
        .await
        .expect("clear");
    assert_eq!(
        waiting_controls(&manager, &thread_id).await,
        ["/goal clear"]
    );
    manager.shutdown().await;
    drop(manager);

    // The first startup after the restart fails; the retry's succeeds.
    let (harness, prompts) = FakeHarness::with_session_scripts(vec![
        vec![
            HarnessEvent::Goal {
                report: NativeGoalReport::Cleared,
            },
            completed(TurnStatus::Completed),
        ],
        reply("carried on"),
    ])
    .with_start_failure_once("the agent did not start")
    .with_sent_prompts();
    let reopened = open_test_manager_with_journal(harness, host, Arc::clone(&journal)).await;
    let cut = {
        let handle = reopened.inner.handle(&thread_id).await.expect("thread");
        let record = handle.lock().await;
        record
            .meta
            .restart
            .interrupted
            .as_ref()
            .expect("the restart marked the turn")
            .turn_id
            .clone()
    };
    let mut events = reopened.subscribe();
    reopened
        .continue_thread(&thread_id, &cut)
        .await
        .expect("continue");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    let_spawned_resumes_run().await;
    assert!(
        prompts.get().is_empty(),
        "Continue ran past the clear: {:?}",
        prompts.get()
    );
    assert!(!reopened.turn_in_flight(&thread_id).await);
    assert_eq!(
        waiting_controls(&reopened, &thread_id).await,
        ["/goal clear"],
        "the failed startup dropped the clear Claude never heard"
    );

    // The person retries Continue's row.
    let row = reopened
        .thread_queue(&thread_id, 0)
        .await
        .expect("queue")
        .queued
        .first()
        .expect("Continue's prompt waits in the queue")
        .message_id
        .clone();
    reopened
        .queue_message(&thread_id, &row, QueueAction::SendNow { turn_id: None })
        .await
        .expect("send now");
    for _ in 0..2 {
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    }
    let sent = prompts.get();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0], "/goal clear", "{sent:?}");
    assert!(sent[1].contains(RESTART_CONTINUE_PROMPT), "{sent:?}");
    assert!(waiting_controls(&reopened, &thread_id).await.is_empty());
    reopened.shutdown().await;
}
