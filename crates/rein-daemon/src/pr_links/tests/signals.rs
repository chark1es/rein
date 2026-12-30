//! The watch's approval, unmarked-check, no-check, rebase, merge-queue,
//! edited-comment and bot-progress events (R011–R017).

use chrono::TimeDelta;
use rein_forge::{MergeQueueHistory, MergeQueueRemoval, PendingApproval};
use rein_protocol::{ForgeDiffSide, ForgeReviewComment, ForgeReviewThread};

use super::super::watch_memory::NO_CHECKS_AFTER;
use super::*;

/// A watched PR whose baseline is the mock's current state.
async fn watching(
    setup: impl FnOnce(&mut MockState),
) -> (Arc<PrLinkService>, Arc<MockSource>, Arc<MockSink>) {
    let (service, source, sink) = service().await;
    source.set(setup);
    watched(&service, &sink, &thread("th_signals")).await;
    (service, source, sink)
}

fn messages(sink: &MockSink) -> Vec<String> {
    sink.wakes()
        .into_iter()
        .map(|(_, message)| message)
        .collect()
}

fn set_head(state: &mut MockState, head: &str) {
    state.pr = detail(ForgePrState::Open, head, ForgeMergeable::Mergeable);
    state.checks.head_sha = head.into();
}

fn held(run: &str, environment: Option<&str>) -> PendingApproval {
    PendingApproval {
        run_id: run.into(),
        name: "Deploy".into(),
        environment: environment.map(ToOwned::to_owned),
        url: Some(format!("https://github.com/rein/api/actions/runs/{run}")),
    }
}

fn removal(id: &str, removed_at: DateTime<Utc>, reason: Option<&str>) -> MergeQueueHistory {
    MergeQueueHistory {
        last_removal: Some(MergeQueueRemoval {
            id: id.into(),
            removed_at,
            reason: reason.map(ToOwned::to_owned),
        }),
    }
}

fn inline(id: &str, author: &str, body: &str) -> ForgeReviewThread {
    ForgeReviewThread {
        thread_id: format!("t-{id}"),
        path: "src/lib.rs".into(),
        line: Some(3),
        side: ForgeDiffSide::Right,
        resolved: false,
        outdated: false,
        comments: vec![ForgeReviewComment {
            comment_id: id.into(),
            thread_id: Some(format!("t-{id}")),
            author: author.into(),
            body: body.into(),
            created_at: at(2),
            updated_at: None,
            web_url: Some(format!("https://github.com/rein/api/pull/7#r{id}")),
            path: "src/lib.rs".into(),
            line: Some(3),
            side: ForgeDiffSide::Right,
            in_reply_to: None,
        }],
    }
}

fn review(author: &str, body: &str) -> ForgeReview {
    ForgeReview {
        author: author.into(),
        state: ForgeReviewState::ChangesRequested,
        submitted_at: Some(at(5)),
        body: Some(body.into()),
    }
}

// A push between the reads of one poll.

/// The head commit of the PR and of the checks in the only watcher's baseline.
fn baseline_heads(service: &PrLinkService) -> (Option<String>, String) {
    let watches = service.lock_watches();
    let baseline = watches
        .prs
        .values()
        .flat_map(|watched| watched.watchers.values())
        .find_map(|watch| watch.seen.baseline.as_ref())
        .expect("a baseline");
    (
        baseline.summary.head_sha.clone(),
        baseline.checks.head_sha.clone(),
    )
}

fn failing(head: &str, name: &str) -> ForgeChecks {
    checks(
        head,
        vec![check(name, ForgeCheckStatus::Failure, Some(true), Some(3))],
    )
}

#[tokio::test]
async fn a_push_between_the_pr_and_its_checks_starts_the_read_over() {
    let (service, source, sink) = watching(|_| {}).await;
    source.reset_calls();
    // The PR is read at sha-1; the checks read after it already sees sha-2.
    source.set(|state| state.checks = failing("sha-2", "build"));
    let (started, release) = source.gate_next_checks();
    let poll = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.poll_once().await }
    });
    started.await.expect("the checks read is waiting");
    source.set(|state| {
        set_head(state, "sha-2");
        state.checks = failing("sha-2", "test");
    });
    release.send(()).expect("release the checks read");
    poll.await.expect("poll");

    assert_eq!(source.get_pr_calls(), 2, "the whole read is repeated");
    assert_eq!(
        baseline_heads(&service),
        (Some("sha-2".into()), "sha-2".into())
    );
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("test"), "{told:?}");
    assert!(!told[0].contains("build"), "{told:?}");
}

#[tokio::test]
async fn a_push_between_the_checks_and_the_signals_starts_the_read_over() {
    let (service, source, sink) = watching(|_| {}).await;
    source.reset_calls();
    // PR and checks are both read at sha-1, where `build` failed; only the
    // signals, read last, see the push.
    source.set(|state| state.checks = failing("sha-1", "build"));
    let (started, release) = source.gate_next_checks();
    let poll = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.poll_once().await }
    });
    started.await.expect("the checks read is waiting");
    source.set(|state| {
        state.checks = checks("sha-2", Vec::new());
        set_head(state, "sha-2");
        state.signals.head_sha = Some("sha-2".into());
        state.signals.approvals = Some(vec![held("6", None)]);
    });
    release.send(()).expect("release the checks read");
    poll.await.expect("poll");

    assert_eq!(source.get_pr_calls(), 2, "the whole read is repeated");
    assert_eq!(
        baseline_heads(&service),
        (Some("sha-2".into()), "sha-2".into())
    );
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("/actions/runs/6"), "{told:?}");
    assert!(!told[0].contains("Checks failed"), "{told:?}");
}

#[tokio::test]
async fn retargeting_to_another_branch_at_the_same_commit_restarts_the_read() {
    let (service, source, sink) = watching(|_| {}).await;
    source.reset_calls();
    let (started, release) = source.gate_next_checks();
    let poll = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.poll_once().await }
    });
    started.await.expect("checks in flight");
    source.set(|state| {
        state.pr.summary.base_branch = "Main".into();
        state.signals.base_branch = Some("Main".into());
        state.signals.base_sha = state.pr.base_sha.clone();
        state.signals.rebase_required = Some(true);
    });
    release.send(()).expect("release checks");
    poll.await.expect("poll");
    assert_eq!(source.get_pr_calls(), 2);
    let told = messages(&sink);
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("behind “Main”"), "{told:?}");
}

#[tokio::test]
async fn a_head_that_keeps_moving_wakes_nothing_and_keeps_the_baseline() {
    let (service, source, sink) = watching(|_| {}).await;
    source.reset_calls();
    source.set(|state| state.checks = failing("sha-2", "build"));
    service.poll_once().await;
    assert_eq!(source.get_pr_calls(), MAX_HEAD_READS as usize);
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));
    assert_eq!(
        baseline_heads(&service),
        (Some("sha-1".into()), "sha-1".into())
    );

    source.set(|state| set_head(state, "sha-2"));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1, "{:?}", messages(&sink));
}

#[test]
fn a_read_that_names_no_head_contradicts_nothing() {
    assert!(same_head(Some("ABC"), Some("abc")));
    assert!(!same_head(Some("abc"), Some("abd")));
    assert!(same_head(None, Some("abc")));
    assert!(same_head(Some("abc"), None));
    assert!(same_head(Some("abc"), Some("")));
}

// R011: approvals.

#[tokio::test]
async fn a_held_deployment_wakes_once_per_environment() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| state.signals.approvals = Some(vec![held("5", Some("staging"))]));
    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("waiting for someone to approve"));
    assert!(told[0].contains("Deploy (deployment to staging)"));
    assert!(told[0].contains("/actions/runs/5"));

    // Approved, and the next environment of the same run waits.
    source.set(|state| state.signals.approvals = Some(vec![held("5", Some("production"))]));
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("production"));
}

#[tokio::test]
async fn an_approval_that_waited_before_the_watch_is_told_once() {
    // A fork's workflow is often held before the agent starts watching. It
    // never changes on its own, so it would otherwise stay unsaid.
    let (service, source, sink) = watching(|state| {
        state.checks = checks("sha-1", Vec::new());
        state.signals.approvals = Some(vec![held("5", None)]);
    })
    .await;
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);

    // Watching again on the same commit does not repeat it.
    service
        .watch(&thread("th_signals"), &repo(), 7)
        .await
        .expect("watch again");
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1, "{:?}", messages(&sink));

    // The same hold on a new commit is news.
    source.set(|state| {
        set_head(state, "sha-2");
        state.signals.approvals = Some(vec![held("6", None)]);
    });
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 2);
}

/// The agent reads what waits in the answer to its own request, so the poll
/// after it has nothing to add. The queue is not in that answer.
#[tokio::test]
async fn what_the_answer_to_a_watch_says_is_not_told_again() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.signals.approvals = Some(vec![held("5", Some("staging"))]);
        state.signals.rebase_required = Some(true);
        state.signals.merge_queue = Some(removal(
            "e1",
            Utc::now() + TimeDelta::minutes(1),
            Some("someone removed it"),
        ));
    });
    let start = service
        .watch_with_grant(&thread("th_signals"), &repo(), 7, None)
        .await
        .expect("watch again");
    let text = start.text("rein/api#7");
    assert!(
        text.contains("Waiting for approval: “Deploy (deployment to staging)”"),
        "{text}"
    );
    assert!(text.contains("It is behind “main”"), "{text}");

    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("removed from the merge queue"), "{told:?}");
    assert!(!told[0].contains("approve"), "{told:?}");
    assert!(!told[0].contains("behind"), "{told:?}");
}

/// An older daemon stored what a waiting watch was told without a memory. Its
/// comments are not new after the update, and what waited still arrives.
#[test]
fn a_baseline_stored_without_a_memory_is_read() {
    let mut told = PrSnapshot {
        ci: None,
        synthetic: 0,
        summary: summary(ForgePrState::Open, "sha-1"),
        mergeable: ForgeMergeable::Mergeable,
        checks: checks("sha-1", Vec::new()),
        comments: Some(comments(vec![comment("1", "alice", "old")], Vec::new())),
        signals: PrWatchSignals::default(),
        memory: WatchMemory::default(),
    };
    let mut stored = serde_json::to_value(&told).expect("json");
    let fields = stored.as_object_mut().expect("object");
    assert!(fields.remove("memory").is_some());
    let mut baseline: PrSnapshot = serde_json::from_value(stored).expect("an older row");
    assert!(baseline.memory.is_unset());

    baseline.memory = WatchMemory::start(&baseline, false, Utc::now());
    told.comments
        .as_mut()
        .unwrap()
        .comments
        .push(comment("2", "alice", "still waits"));
    let events = baseline
        .memory
        .advance(&told, "", false, Some("me"), Utc::now());
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(
        &events[0],
        WatchEvent::Comment { excerpt, .. } if excerpt == "still waits"
    ));
}

#[tokio::test]
async fn a_check_that_needs_an_action_wakes_on_any_forge() {
    // GitLab's blocking manual job has no run list; the check speaks.
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![check(
                "deploy-prod",
                ForgeCheckStatus::ActionRequired,
                Some(true),
                None,
            )],
        );
    });
    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("deploy-prod"));
}

#[tokio::test]
async fn losing_the_run_list_neither_repeats_nor_invents_an_approval() {
    let waiting = || {
        let mut job = check(
            "deploy",
            ForgeCheckStatus::ActionRequired,
            Some(false),
            None,
        );
        job.details_url = Some("https://github.com/rein/api/actions/runs/5/job/9".into());
        checks("sha-1", vec![job])
    };
    let (service, source, sink) = watching(|_| {}).await;
    // The run list is readable and says this run only waits for a timer.
    source.set(|state| {
        state.checks = waiting();
        state.signals.approvals = Some(Vec::new());
    });
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| state.signals.approvals = Some(vec![held("5", Some("production"))]));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
    // Without the list the job itself shows the same hold.
    source.set(|state| state.signals.approvals = None);
    service.poll_once().await;
    source.set(|state| state.signals.approvals = Some(vec![held("5", Some("production"))]));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1, "{:?}", messages(&sink));
}

#[tokio::test]
async fn an_undelivered_approval_is_told_again() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| state.signals.approvals = Some(vec![held("5", None)]));
    sink.fail_next_wakes(1);
    service.poll_once().await;
    assert!(messages(&sink).is_empty());
    service.poll_once().await;
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
}

// R012: all observed checks passed, nothing marked required.

#[tokio::test]
async fn unmarked_checks_pass_once_until_one_joins_or_fails() {
    let run = |name: &str, status| check(name, status, None, Some(3));
    let (service, source, sink) = watching(|state| {
        state.checks = checks(
            "sha-1",
            vec![
                run("build", ForgeCheckStatus::Success),
                run("test", ForgeCheckStatus::InProgress),
            ],
        );
    })
    .await;
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![
                run("build", ForgeCheckStatus::Success),
                run("test", ForgeCheckStatus::Skipped),
            ],
        );
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("All 2 checks passed"));
    assert!(told[0].contains("is unknown"));

    // A re-run that passes again is not news.
    for status in [ForgeCheckStatus::InProgress, ForgeCheckStatus::Success] {
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![run("build", ForgeCheckStatus::Success), run("test", status)],
            );
        });
        service.poll_once().await;
    }
    assert_eq!(messages(&sink).len(), 1);

    // A failure is, and so is passing after it.
    for status in [ForgeCheckStatus::Failure, ForgeCheckStatus::Success] {
        source.set(|state| state.checks = checks("sha-1", vec![run("build", status)]));
        service.poll_once().await;
    }
    let told = messages(&sink);
    assert_eq!(told.len(), 3, "{told:?}");
    assert!(told[1].contains("Checks failed"));
    assert!(told[2].contains("The one check passed"));
}

#[tokio::test]
async fn a_repository_without_required_checks_says_so() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![check(
                "build",
                ForgeCheckStatus::Success,
                Some(false),
                Some(3),
            )],
        );
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("marks none of them as required"));
    assert!(!told[0].contains("unknown"));
}

#[tokio::test]
async fn an_unknown_status_holds_a_pass_back_and_a_held_run_is_named_in_it() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![
                check("build", ForgeCheckStatus::Success, None, Some(3)),
                check("scan", ForgeCheckStatus::Unknown, None, None),
            ],
        );
    });
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![check("build", ForgeCheckStatus::Success, None, Some(3))],
        );
        state.signals.approvals = Some(vec![held("5", None)]);
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("The one check passed"), "{told:?}");
    assert!(
        told[0]
            .contains("Waiting for approval: “Deploy” https://github.com/rein/api/actions/runs/5."),
        "{told:?}"
    );
    assert!(
        !told[0].contains("waiting for someone"),
        "said once: {told:?}"
    );
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
}

// R013: no checks after a timeout.

#[tokio::test]
async fn silence_is_reported_after_the_timeout_and_once() {
    use crate::threads::LinkFactsSource;
    let (service, source, sink) =
        watching(|state| state.checks = checks("sha-1", Vec::new())).await;
    let start = Utc::now();
    service
        .poll_at(start + NO_CHECKS_AFTER - TimeDelta::minutes(1))
        .await;
    assert!(messages(&sink).is_empty());
    service
        .poll_at(start + NO_CHECKS_AFTER + TimeDelta::seconds(1))
        .await;
    service.poll_at(start + NO_CHECKS_AFTER * 3).await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("No checks have reported"));
    assert!(told[0].contains("after 15 minutes"));
    let queued = sink.last_news.lock().unwrap()[0].clone();
    source.set(|s| s.pr.base_sha = Some("new-base".into()));
    service.poll_at(start + NO_CHECKS_AFTER * 4).await;
    assert!(service.current_news(&thread("th_signals"), &queued));
    let mut expected = check("new rule", ForgeCheckStatus::Queued, Some(true), None);
    expected.expected = Some(true);
    set_checks(&source, "sha-1", vec![expected]);
    service.poll_at(start + NO_CHECKS_AFTER * 5).await;
    assert!(!service.current_news(&thread("th_signals"), &queued));
}

#[tokio::test]
async fn silence_after_a_push_is_news_only_where_checks_are_likely() {
    for (had_checks, wakes) in [(false, 1), (true, 2)] {
        let (service, source, sink) =
            watching(|state| state.checks = checks("sha-1", Vec::new())).await;
        let start = Utc::now();
        service.poll_at(start + NO_CHECKS_AFTER * 2).await;
        assert_eq!(messages(&sink).len(), 1);
        if had_checks {
            source.set(|state| {
                state.checks = checks(
                    "sha-1",
                    vec![check("build", ForgeCheckStatus::InProgress, None, None)],
                );
            });
            service.poll_at(start + NO_CHECKS_AFTER * 3).await;
        }
        source.set(|state| {
            set_head(state, "sha-2");
            state.checks = checks("sha-2", Vec::new());
        });
        service.poll_at(start + NO_CHECKS_AFTER * 4).await;
        service.poll_at(start + NO_CHECKS_AFTER * 6).await;
        assert_eq!(messages(&sink).len(), wakes, "{:?}", messages(&sink));
    }
}

#[tokio::test]
async fn silence_names_required_checks_and_waits_for_an_approval() {
    let (service, source, sink) = watching(|state| {
        let mut build = check("build", ForgeCheckStatus::Queued, Some(true), None);
        build.expected = Some(true);
        state.checks = checks("sha-1", vec![build]);
        state.signals.approvals = Some(vec![held("5", None)]);
    })
    .await;
    let start = Utc::now();
    service.poll_at(start + NO_CHECKS_AFTER * 2).await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(!told[0].contains("No checks have reported"), "{told:?}");

    source.set(|state| state.signals.approvals = Some(Vec::new()));
    service.poll_at(start + NO_CHECKS_AFTER * 3).await;
    assert_eq!(messages(&sink).len(), 1);
    service.poll_at(start + NO_CHECKS_AFTER * 4).await;
    let told = messages(&sink);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("The branch rules require: “build”."));
}

// R014: a rebase is not a conflict.

#[tokio::test]
async fn a_required_base_update_at_watch_start_is_reported_once() {
    let (service, _, sink) = watching(|state| state.signals.rebase_required = Some(true)).await;
    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("behind “main”"));
}

#[tokio::test]
async fn a_branch_behind_its_base_is_not_called_a_conflict() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| state.signals.rebase_required = Some(true));
    service.poll_once().await;
    // GitHub answers "unknown" while it works the state out again.
    source.set(|state| state.signals.rebase_required = None);
    service.poll_once().await;
    source.set(|state| state.signals.rebase_required = Some(true));
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("behind “main”"));
    assert!(told[0].contains("not a merge conflict"));

    // Updated, then the base moves again.
    source.set(|state| state.signals.rebase_required = Some(false));
    service.poll_once().await;
    source.set(|state| state.signals.rebase_required = Some(true));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 2);
}

#[tokio::test]
async fn a_conflict_hides_the_rebase_until_it_is_solved() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.pr = detail(ForgePrState::Open, "sha-1", ForgeMergeable::Conflicting);
        state.signals.rebase_required = Some(true);
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("now has merge conflicts"));
    assert!(!told[0].contains("behind"));

    source.set(|state| set_head(state, "sha-1"));
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("behind “main”"));
}

#[tokio::test]
async fn queued_merge_instructions_follow_the_latest_condition_on_the_same_head() {
    use crate::threads::LinkFactsSource;
    let (service, source, sink) =
        watching(|s| s.signals.merge_queue = Some(MergeQueueHistory::default())).await;
    let id = thread("th_signals");
    source.set(|s| {
        s.pr.mergeable = ForgeMergeable::Conflicting;
        s.signals.merge_queue = Some(removal("e1", at(4), None));
    });
    service.poll_once().await;
    let queued: Vec<PrNews> =
        serde_json::from_slice(&serde_json::to_vec(&*sink.last_news.lock().unwrap()).unwrap())
            .unwrap();
    assert_eq!(queued.len(), 2);
    let conflict = queued
        .iter()
        .find(|p| p.text.contains("conflicts"))
        .unwrap();
    let removal = queued.iter().find(|p| p.block.is_none()).unwrap();
    source.set(|s| s.pr.mergeable = ForgeMergeable::Unknown);
    service.poll_once().await;
    assert!(service.current_news(&id, conflict));

    source.set(|s| {
        s.pr.mergeable = ForgeMergeable::Mergeable;
        s.signals.rebase_required = Some(true);
    });
    service.poll_once().await;
    assert!(!service.current_news(&id, conflict));
    assert!(service.current_news(&id, removal));
    let main = sink.last_news.lock().unwrap()[0].clone();
    assert!(main.text.contains("behind “main”"));
    source.set(|s| s.signals.rebase_required = None);
    service.poll_once().await;
    assert!(service.current_news(&id, &main));

    source.set(|s| {
        s.pr.summary.base_branch = "release".into();
        s.signals.rebase_required = Some(true);
    });
    service.poll_once().await;
    assert!(!service.current_news(&id, &main));
    let release = sink.last_news.lock().unwrap()[0].clone();
    assert!(release.text.contains("behind “release”"));
    source.set(|s| s.signals.rebase_required = Some(false));
    service.poll_once().await;
    let (restored, _, sink) = service_with_journal(service.journal.clone());
    sink.add(&id);
    restored.restore_watches().await;
    assert!(!restored.current_news(&id, &release));
    assert!(restored.current_news(&id, removal));
}

#[tokio::test]
async fn a_block_that_returns_after_its_notice_was_pruned_while_busy_is_news() {
    use crate::threads::LinkFactsSource;
    for conflict in [true, false] {
        let (service, source, sink) = watching(|_| {}).await;
        let id = thread("th_signals");
        let blocked = |state: &mut MockState| {
            if conflict {
                state.pr.mergeable = ForgeMergeable::Conflicting;
            } else {
                state.signals.rebase_required = Some(true);
            }
        };
        source.set(blocked);
        service.poll_once().await;
        let queued = sink.last_news.lock().unwrap()[0].clone();
        sink.set_busy(&id, true);
        source.set(|s| {
            s.pr.mergeable = ForgeMergeable::Mergeable;
            s.signals.rebase_required = Some(false);
        });
        service.poll_once().await;
        assert!(!service.current_news(&id, &queued));
        source.set(blocked);
        service.poll_once().await;
        assert_eq!(messages(&sink).len(), 1);
        sink.set_busy(&id, false);
        service.poll_held(&id).await;
        service.poll_once().await;
        assert_eq!(messages(&sink), vec![queued.text.clone(), queued.text]);
    }
}

// R015: removal from the merge queue.

#[tokio::test]
async fn leaving_the_merge_queue_says_why_and_old_removals_stay_quiet() {
    let (service, source, sink) =
        watching(|state| state.signals.merge_queue = Some(removal("e1", at(1), None))).await;
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| {
        state.signals.merge_queue = Some(removal("e2", at(2), Some("the queue's checks failed")));
    });
    service.poll_once().await;
    // A read that cannot tell does not make the same removal new again.
    source.set(|state| state.signals_error = Some(PrSourceError::Transient("HTTP 502".into())));
    service.poll_once().await;
    source.set(|state| state.signals_error = None);
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("removed from the merge queue without merging"));
    assert!(told[0].contains("Reason: the queue's checks failed."));

    source.set(|state| state.signals.merge_queue = Some(removal("e3", at(3), None)));
    service.poll_once().await;
    assert!(messages(&sink)[1].contains("gave no reason"));
}

#[tokio::test]
async fn a_queue_the_baseline_could_not_read_goes_by_time() {
    for (removed_at, wakes) in [
        (Utc::now() - TimeDelta::hours(1), 0),
        (Utc::now() + TimeDelta::minutes(1), 1),
    ] {
        let (service, source, sink) = watching(|_| {}).await;
        source.set(|state| state.signals.merge_queue = Some(removal("e1", removed_at, None)));
        service.poll_once().await;
        service.poll_once().await;
        assert_eq!(messages(&sink).len(), wakes, "{:?}", messages(&sink));
    }
}

#[tokio::test]
async fn a_merge_is_the_only_news_of_a_pr_that_left_the_queue_by_merging() {
    let (service, source, sink) =
        watching(|state| state.signals.merge_queue = Some(MergeQueueHistory::default())).await;
    source.set(|state| {
        state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        state.signals.merge_queue = Some(removal("e1", at(3), None));
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("was merged"));
    assert!(!told[0].contains("merge queue"));
}

#[tokio::test]
async fn failed_signals_keep_the_watch_and_a_rate_limit_pauses_it() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.signals_error = Some(PrSourceError::Transient("HTTP 502".into()));
        state.pr = detail(ForgePrState::Open, "sha-1", ForgeMergeable::Conflicting);
    });
    service.poll_once().await;
    assert_eq!(
        messages(&sink).len(),
        1,
        "the rest of the read still counts"
    );

    source.set(|state| {
        state.signals_error = Some(PrSourceError::RateLimited {
            retry_after: Some(600),
        });
    });
    service.poll_once().await;
    source.reset_calls();
    service.poll_once().await;
    assert_eq!(source.get_pr_calls(), 0, "the watch waits out the limit");
}

// R016: edits.

#[tokio::test]
async fn a_meaningful_edit_wakes_and_a_cosmetic_or_own_one_does_not() {
    let page = |body: &str, own: &str, verdict: &str| {
        let mut page = comments(Vec::new(), vec![review("bob", verdict)]);
        page.threads = vec![inline("r1", "alice", body), inline("r2", "me", own)];
        page
    };
    let (service, source, sink) =
        watching(|state| state.comments = page("Rename this.", "ok", "Fix the lock.")).await;

    source.set(|state| {
        state.comments = page("Rename  this.\n<!-- seen -->", "done", "Fix the lock.");
    });
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| {
        state.comments = page(
            "Rename this to `load`.",
            "done",
            "Fix the lock and the leak.",
        );
    });
    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("alice edited a comment"));
    assert!(told[0].contains("Rename this to `load`."));
    assert!(told[0].contains("pull/7#rr1"));
    assert!(told[0].contains("bob edited their review"));
}

#[tokio::test]
async fn a_comment_a_truncated_read_left_out_is_not_new_when_it_returns() {
    let (service, source, sink) =
        watching(|state| state.comments = comments(vec![comment("1", "alice", "a")], Vec::new()))
            .await;
    source.set(|state| state.comments = comments(Vec::new(), Vec::new()));
    service.poll_once().await;
    source.set(|state| {
        state.comments = comments(vec![comment("1", "alice", "a")], Vec::new());
    });
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));
}

#[tokio::test]
async fn comments_that_share_an_id_are_not_edits_of_each_other() {
    // Azure DevOps counts comments from one in every thread.
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.comments.threads = vec![
            inline("1", "alice", "first"),
            inline("1", "alice", "second"),
        ];
    });
    service.poll_once().await;
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("first") && told[0].contains("second"));
}

#[tokio::test]
async fn a_status_bot_rewriting_its_comment_is_not_an_edit() {
    let page = |body: &str| comments(vec![comment("1", "vercel[bot]", body)], Vec::new());
    let (service, source, sink) = watching(|state| state.comments = page("Building")).await;
    source.set(|state| state.comments = page("Ready"));
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));
}

#[tokio::test]
async fn a_typo_fixed_is_silent_and_later_edits_start_from_it() {
    let page = |body: &str| comments(vec![comment("1", "alice", body)], Vec::new());
    let (service, source, sink) =
        watching(|state| state.comments = page("Pleese rename this.")).await;
    source.set(|state| state.comments = page("Please rename this."));
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| state.comments = page("Please rename this and drop the retry."));
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("drop the retry"), "{told:?}");
}

// R017: progress-only bot messages.

const RABBIT_BUSY: &str = "<!-- This is an auto-generated comment: review in progress by \
    coderabbit.ai -->\n\n> [!NOTE]\n> Currently processing new changes in this PR.\n";

#[tokio::test]
async fn bot_progress_is_silent_and_its_result_is_not() {
    let codex = |status: &str, findings: bool| {
        format!(
            "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 \
             {{\"code_review\":{{\"status\":\"{status}\",\"has_any_findings\":{findings},\
             \"has_unresolved_findings\":{findings}}}}} -->\nCodex review: {status}"
        )
    };
    let page = |rabbit: &str, codex: &str| {
        comments(
            vec![
                comment("1", "coderabbitai[bot]", rabbit),
                comment("2", "chatgpt-codex-connector[bot]", codex),
            ],
            Vec::new(),
        )
    };
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| state.comments = page(RABBIT_BUSY, &codex("running", false)));
    service.poll_once().await;
    assert!(messages(&sink).is_empty(), "{:?}", messages(&sink));

    source.set(|state| {
        state.comments = page(
            "## Walkthrough\nThe retry never stops.",
            &codex("completed", true),
        );
    });
    service.poll_once().await;
    let told = messages(&sink);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("coderabbitai[bot] commented"));
    assert!(told[0].contains("The retry never stops."));
    assert!(told[0].contains("Codex review: completed"));

    // The next push shows the notice again and ends in the same result.
    source.set(|state| state.comments = page(RABBIT_BUSY, &codex("running", false)));
    service.poll_once().await;
    source.set(|state| {
        state.comments = page(
            "## Walkthrough\nThe retry never stops.",
            &codex("completed", true),
        );
    });
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1, "{:?}", messages(&sink));
}

#[tokio::test]
async fn failed_pre_merge_checks_under_a_progress_notice_are_told_once() {
    let page = |rabbit: String| comments(vec![comment("1", "coderabbitai[bot]", &rabbit)], vec![]);
    let failed = format!(
        "{RABBIT_BUSY}<!-- pre_merge_checks_walkthrough_start -->\nFailed checks (1 warning): \
         Docstring coverage\n<!-- pre_merge_checks_walkthrough_end -->"
    );
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| state.comments = page(failed.clone()));
    service.poll_once().await;
    source.set(|state| state.comments = page(format!("{failed}\nStill processing.")));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1, "{:?}", messages(&sink));
}

#[tokio::test]
async fn a_bots_inline_finding_is_always_told() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|state| {
        state.comments.threads = vec![inline("9", "coderabbitai", "**Handle the error.**")];
    });
    service.poll_once().await;
    assert!(messages(&sink)[0].contains("Handle the error."));
}

#[tokio::test]
async fn advisory_pass_waits_for_actions_even_before_the_first_job() {
    use rein_forge::{WorkflowRun, WorkflowRuns};
    let (service, source, sink) = watching(|_| {}).await;
    let run = WorkflowRun {
        id: "123".into(),
        name: "test".into(),
        url: Some("https://github.com/rein/api/actions/runs/123".into()),
    };
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![check(
                "lint",
                ForgeCheckStatus::Success,
                Some(false),
                Some(1),
            )],
        );
        state.signals.workflows = WorkflowRuns::Unavailable;
    });
    service.poll_once().await;
    source.set(|state| state.signals.workflows = WorkflowRuns::Unfinished(vec![run.clone()]));
    service.poll_once().await;
    let mut job = check("test", ForgeCheckStatus::InProgress, Some(false), None);
    job.details_url = Some(format!("{}/job/789", run.url.unwrap()));
    source.set(|state| state.checks = checks("sha-1", vec![job]));
    service.poll_once().await;
    assert_eq!(
        service
            .lock_watches()
            .prs
            .values()
            .next()
            .unwrap()
            .watchers
            .values()
            .next()
            .unwrap()
            .seen
            .baseline
            .as_ref()
            .unwrap()
            .checks
            .pending,
        1
    );
    assert!(messages(&sink).is_empty());
    source.set(|state| {
        state.checks = checks(
            "sha-1",
            vec![check(
                "test",
                ForgeCheckStatus::Success,
                Some(false),
                Some(2),
            )],
        );
        state.signals.workflows = WorkflowRuns::Unfinished(vec![]);
    });
    service.poll_once().await;
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
}

#[test]
fn a_required_pass_still_counts_while_an_unrelated_workflow_is_queued() {
    let mut result = checks(
        "sha-1",
        vec![check(
            "build",
            ForgeCheckStatus::Success,
            Some(true),
            Some(2),
        )],
    );
    include_workflows(
        &mut result,
        &rein_forge::WorkflowRuns::Unfinished(vec![rein_forge::WorkflowRun {
            id: "77".into(),
            name: "other".into(),
            url: None,
        }]),
    );
    assert_eq!(result.pending, 1);
    assert!(CheckGate::of(&result).passed());
}

#[tokio::test]
async fn a_changed_base_or_a_late_close_cannot_announce_a_pass() {
    for ended in [true, false] {
        let (service, source, sink) = watching(|_| {}).await;
        source.reset_calls();
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Success,
                    Some(true),
                    Some(3),
                )],
            );
            state.signals.ended = ended;
            if !ended {
                state.signals.base_sha = Some("other-base".into());
            }
        });
        service.poll_once().await;
        assert_eq!(source.get_pr_calls(), MAX_HEAD_READS as usize);
        assert!(messages(&sink).is_empty());
    }
}

#[tokio::test]
async fn a_pending_start_does_not_swallow_an_approval() {
    let (service, source, sink) = watching(|state| {
        state.pending_head = Some("sha-1".into());
        state.error = Some(PrSourceError::Transient("down".into()));
    })
    .await;
    source.set(|state| {
        state.error = None;
        state.signals.approvals = Some(vec![held("7", None)]);
    });
    service.poll_once().await;
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
    assert!(messages(&sink)[0].contains("/actions/runs/7"));
}

#[tokio::test]
async fn a_cancelled_workflow_without_jobs_leaves_no_pending_row() {
    use rein_forge::{WorkflowRun, WorkflowRuns};
    let (service, source, _) = watching(|state| {
        state.checks = checks("sha-1", vec![]);
        state.signals.workflows = WorkflowRuns::Unfinished(vec![WorkflowRun {
            id: "123".into(),
            name: "ci".into(),
            url: None,
        }]);
    })
    .await;
    source.set(|state| state.signals.workflows = WorkflowRuns::Unfinished(vec![]));
    service.poll_once().await;
    assert_eq!(
        service
            .lock_watches()
            .prs
            .values()
            .next()
            .unwrap()
            .watchers
            .values()
            .next()
            .unwrap()
            .seen
            .baseline
            .as_ref()
            .unwrap()
            .checks
            .pending,
        0
    );
}

#[tokio::test]
async fn restart_does_not_repeat_an_accepted_approval() {
    let (service, source, sink) = watching(|_| {}).await;
    source.set(|s| s.signals.approvals = Some(vec![held("77", None)]));
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
    let restored = PrLinkService::new(service.journal.clone(), source.clone(), sink.clone());
    restored.restore_watches().await;
    restored.poll_once().await;
    restored.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
    source.set(|s| s.signals.approvals = Some(vec![held("78", None)]));
    restored.poll_once().await;
    assert_eq!(messages(&sink).len(), 2);
}

#[tokio::test]
async fn workflows_without_jobs_neither_retire_nor_repeat_a_failure() {
    use crate::threads::LinkFactsSource;
    use rein_forge::{WorkflowRun, WorkflowRuns};

    let (service, source, sink) = watching(|_| {}).await;
    let failed = check("failed", ForgeCheckStatus::Failure, Some(true), Some(3));
    set_checks(&source, "sha-1", vec![failed.clone()]);
    service.poll_once().await;
    let part = sink.last_news.lock().unwrap()[0].clone();
    assert!(part.text.contains("Checks failed"));
    for run in ["123", "456"] {
        source.set(|state| {
            state.checks = checks("sha-1", vec![]);
            state.signals.workflows = WorkflowRuns::Unfinished(vec![WorkflowRun {
                id: run.into(),
                name: "queued".into(),
                url: None,
            }]);
        });
        service.poll_once().await;
        assert!(service.current_news(&thread("th_signals"), &part));
    }
    source.set(|state| {
        state.checks = checks("sha-1", vec![failed]);
        state.signals.workflows = WorkflowRuns::Unfinished(vec![]);
    });
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
}

#[tokio::test]
async fn losing_a_jobless_workflow_needs_a_real_report_before_one_completion() {
    use rein_forge::{WorkflowRun, WorkflowRuns};
    let failed = check("failed", ForgeCheckStatus::Failure, Some(false), Some(3));
    let (service, source, sink) = watching(|state| {
        state.checks = checks("sha-1", vec![failed.clone()]);
        state.signals.workflows = WorkflowRuns::Unfinished(vec![WorkflowRun {
            id: "123".into(),
            name: "queued".into(),
            url: None,
        }]);
    })
    .await;
    source.set(|state| {
        state.checks = checks("sha-1", Vec::new());
        state.signals.workflows = WorkflowRuns::Unfinished(vec![]);
    });
    service.poll_once().await;
    service.poll_once().await;
    assert!(messages(&sink).is_empty());
    source.set(|state| state.checks = checks("sha-1", vec![failed]));
    service.poll_once().await;
    service.poll_once().await;
    assert_eq!(messages(&sink).len(), 1);
    assert!(messages(&sink)[0].contains("other checks"));
}

#[tokio::test]
async fn a_queued_hold_and_failure_survive_progress_elsewhere_and_expire_separately() {
    use crate::threads::LinkFactsSource;
    let (service, source, sink) = watching(|_| {}).await;
    let id = thread("th_signals");
    let read = |other, build| {
        checks(
            "sha-1",
            vec![
                check("build", build, Some(true), Some(3)),
                check("lint", ForgeCheckStatus::Failure, Some(false), Some(2)),
                check("other", other, Some(false), None),
            ],
        )
    };
    source.set(|s| {
        s.signals.approvals = Some(vec![held("5", Some("staging")), held("6", None)]);
        s.checks = read(ForgeCheckStatus::Queued, ForgeCheckStatus::Success);
    });
    service.poll_once().await;
    let queued: Vec<PrNews> =
        serde_json::from_slice(&serde_json::to_vec(&*sink.last_news.lock().unwrap()).unwrap())
            .unwrap();
    assert_eq!(queued.len(), 4, "{queued:?}");
    let current = |text: &str| {
        let part = queued.iter().find(|part| part.text.contains(text)).unwrap();
        service.current_news(&id, part)
    };
    source.set(|s| s.checks = read(ForgeCheckStatus::InProgress, ForgeCheckStatus::Success));
    service.poll_once().await;
    assert!(current("staging"));
    assert!(current("/runs/6"));
    assert!(current("lint"));
    assert!(current("required checks passed"));
    assert_eq!(messages(&sink).len(), 1);

    source.set(|s| {
        s.signals.approvals = Some(vec![held("5", Some("production")), held("6", None)]);
        s.checks = read(ForgeCheckStatus::InProgress, ForgeCheckStatus::Failure);
    });
    service.poll_once().await;
    assert!(!current("staging"));
    assert!(current("/runs/6"));
    assert!(current("lint"));
    assert!(!current("required checks passed"));
    source.set(|s| {
        s.signals.approvals = Some(vec![]);
        s.checks = checks(
            "sha-1",
            vec![check(
                "lint",
                ForgeCheckStatus::Success,
                Some(false),
                Some(4),
            )],
        );
    });
    service.poll_once().await;
    assert!(!current("lint"));
    assert!(!current("/runs/6"));
}

#[tokio::test]
async fn a_base_change_keeps_the_same_failure_and_replaces_only_the_unheard_pass() {
    use crate::threads::LinkFactsSource;
    let (service, source, sink) = watching(|_| {}).await;
    let id = thread("th_signals");
    let jobs = || {
        checks(
            "sha-1",
            vec![
                check("build", ForgeCheckStatus::Success, Some(true), Some(3)),
                check("lint", ForgeCheckStatus::Failure, Some(false), Some(2)),
            ],
        )
    };
    source.set(|s| s.checks = jobs());
    service.poll_once().await;
    let queued = sink.last_news.lock().unwrap().clone();
    let pass = queued.iter().find(|p| p.text.contains("passed")).unwrap();
    let failure = queued.iter().find(|p| p.text.contains("lint")).unwrap();
    source.set(|s| s.pr.base_sha = Some("new-base".into()));
    service.poll_once().await;
    assert!(service.current_news(&id, failure));
    assert!(!service.current_news(&id, pass));
    source.set(|s| s.checks = checks("sha-1", vec![]));
    assert!(news(&service, &sink).await.is_empty());
    // The compact cursor must still owe the pass after a restart.
    let (service, source, sink) = service_with_journal(service.journal.clone());
    sink.add(&id);
    service.restore_watches().await;
    source.set(|s| {
        s.pr.base_sha = Some("new-base".into());
        s.checks = jobs();
    });
    let replacement = news(&service, &sink).await;
    assert_eq!(replacement.len(), 1);
    assert!(replacement[0].contains("required checks passed"));
    assert!(!replacement[0].contains("lint"));
    assert!(!service.current_news(&id, pass));
    assert!(news(&service, &sink).await.is_empty());
}
