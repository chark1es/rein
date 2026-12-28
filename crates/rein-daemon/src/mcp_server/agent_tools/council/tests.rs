//! The council's gate over a real manager, and its rounds over scripted
//! reviewers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rein_mcp::hub::PROVIDER_MAX_OUTPUT_BYTES;
use rein_mcp::provider::{ToolAdmission, ToolProvider as _};
use rein_mcp::session::McpScope;
use rein_protocol::{HarnessKind, HostId, WorkGrant};

use super::super::environment::tests::Setup;
use super::*;
use crate::text_generation::TextGenerationService;

const TOOL: &str = "council_review";
const GATE: &str = "enabled capability";

fn generator(id: &str) -> CouncilReviewer {
    CouncilReviewer::Generator {
        generator_id: id.into(),
    }
}

fn council(enabled: bool) -> CouncilSettings {
    CouncilSettings {
        enabled,
        threshold: 8,
        reviewers: vec![generator("tg_missing")],
    }
}

fn seats(count: usize) -> Vec<Seat> {
    (0..count)
        .map(|index| Seat {
            name: format!("Reviewer {index}"),
            reviewer: generator(&format!("tg_{index}")),
        })
        .collect()
}

fn context() -> ToolCallContext {
    let scope = McpScope::harness(HarnessKind::ClaudeCode, HostId::new("host_box"), None);
    ToolCallContext::new(scope, "rein", Duration::from_secs(300))
}

fn scored(score: i64, feedback: &str) -> Result<String, String> {
    Ok(json!({"score": score, "feedback": feedback}).to_string())
}

fn verdict(replies: Vec<Result<String, String>>, threshold: u8) -> (String, Value) {
    let result = report(&seats(replies.len()), replies, threshold, &Redactor::new());
    let text = result.text_output();
    (text, result.structured_content.expect("structured"))
}

/// A full-access thread in a running turn, with the council's services.
async fn setup() -> Setup {
    let mut setup = Setup::new(None).await;
    let generators = TextGenerationService::open_without_agents(setup.dir.path())
        .and_then(TextGenerationService::with_file_keys)
        .expect("text generation");
    setup.provider.text_generation = Some(Arc::new(generators));
    setup
}

async fn admission(setup: &Setup) -> ToolAdmission {
    let (turn_id, grant) = setup.provider.manager.tool_admission(&setup.caller).await;
    assert!(turn_id.is_some(), "the caller's turn is running");
    ToolAdmission {
        turn_id,
        grant,
        ceiling: None,
    }
}

async fn call(
    setup: &Setup,
    admission: ToolAdmission,
    args: Value,
) -> Result<CallToolResult, ToolError> {
    let context = ToolCallContext::new(setup.scope.clone(), "rein", Duration::from_secs(300))
        .with_admission(admission);
    setup.provider.call_tool(TOOL, args, &context).await
}

async fn listed(setup: &Setup) -> bool {
    let tools = setup.provider.list_tools(&setup.scope).await;
    tools.iter().any(|tool| tool.name == TOOL)
}

#[tokio::test]
async fn the_tool_is_hidden_and_a_cached_name_refused_until_the_person_opts_in() {
    let setup = setup().await;
    let work = json!({"work": "Goal: accept 10 MiB."});
    assert!(!listed(&setup).await, "off by default");
    let refused = call(&setup, admission(&setup).await, work.clone())
        .await
        .expect_err("off by default");
    assert!(refused.message.contains(GATE), "{}", refused.message);

    let store = &setup.provider.settings;
    store.set_council(council(true), true).expect("enable");
    assert!(listed(&setup).await);
    // The one reviewer does not exist, so the round runs and fails.
    let result = call(&setup, admission(&setup).await, work.clone())
        .await
        .expect("a round");
    let round = result.structured_content.expect("structured");
    assert_eq!(round["passed"], false);
    assert_eq!(round["reviews"][0]["status"], "error");
    assert_eq!(
        round["reviews"][0]["reviewer"],
        json!({"kind": "generator", "generator_id": "tg_missing"})
    );

    // Only a turn the person started, and only while it runs.
    let outside = ToolAdmission {
        grant: Some(WorkGrant {
            client_id: "client".into(),
            family: "family".into(),
            ceiling: None,
        }),
        ..admission(&setup).await
    };
    for admission in [ToolAdmission::default(), outside] {
        let refused = call(&setup, admission, work.clone())
            .await
            .expect_err("not a local turn");
        assert!(refused.message.contains(GATE), "{}", refused.message);
    }

    store.set_council(council(false), false).expect("disable");
    assert!(!listed(&setup).await);
    let refused = call(&setup, admission(&setup).await, work)
        .await
        .expect_err("a cached name");
    assert!(refused.message.contains(GATE), "{}", refused.message);
    setup.stop().await;
}

#[tokio::test]
async fn only_nonblank_work_is_accepted() {
    let setup = setup().await;
    setup
        .provider
        .settings
        .set_council(council(true), true)
        .expect("enable");
    for args in [
        json!({}),
        json!({"work": 7}),
        json!({"work": " \n"}),
        json!({"work": "Goal", "threshold": 1}),
    ] {
        let error = call(&setup, admission(&setup).await, args.clone())
            .await
            .expect_err("refused");
        assert!(!error.is_tool_error, "{args}: {}", error.message);
    }
    setup.stop().await;
}

#[test]
fn long_work_is_refused_whole_and_credentials_are_masked() {
    let redactor = Redactor::new();
    let fits = "a ".repeat(MAX_WORK_BYTES / 2);
    assert_eq!(prepared(&fits, &redactor).expect("fits"), fits);
    let error = prepared(&format!("{fits}b"), &redactor).expect_err("too long");
    assert!(
        error.message.contains("Nothing was reviewed"),
        "{}",
        error.message
    );

    let token = format!("ghp_{}", "a".repeat(40));
    let masked = prepared(&format!("Goal: rotate\nkey {token}\nend"), &redactor).expect("masked");
    assert!(!masked.contains(&token), "{masked}");
    assert!(masked.starts_with("Goal: rotate") && masked.ends_with("end"));
    assert!(prepared(&token, &redactor).is_err(), "nothing is left");
}

#[test]
fn the_tool_explains_when_to_review_and_only_accepts_work() {
    let tool = &definitions()[0];
    let description = tool.description.as_deref().expect("description");
    assert!(description.contains("major piece of work"));
    assert!(description.contains("before you merge"));
    assert_eq!(tool.input_schema["required"], json!(["work"]));
    assert_eq!(tool.input_schema["additionalProperties"], false);
}

#[test]
fn every_seat_must_reach_the_threshold_and_equal_is_enough() {
    let (text, round) = verdict(vec![scored(8, "Fine."), scored(9, "Good.")], 8);
    assert_eq!(round["verdict"], "passed");
    assert_eq!(round["passed"], true);
    assert!(text.starts_with("Council review passed: 2 of 2"), "{text}");
    assert!(!text.contains("run council_review again"), "{text}");

    // The average is 9, well over the threshold.
    let (text, round) = verdict(
        vec![
            scored(10, "Great."),
            scored(7, "The limit is off by one."),
            scored(10, "Ship it."),
        ],
        8,
    );
    assert_eq!(round["verdict"], "failed");
    assert_eq!(round["passed"], false);
    assert_eq!(round["threshold"], 8);
    let reviews = round["reviews"].as_array().expect("reviews");
    let read: Vec<_> = reviews
        .iter()
        .map(|review| (review["seat"].as_u64(), review["status"].as_str()))
        .collect();
    assert_eq!(
        read,
        [
            (Some(1), Some("passed")),
            (Some(2), Some("below_threshold")),
            (Some(3), Some("passed")),
        ]
    );
    assert_eq!(reviews[1]["score"], 7);
    assert_eq!(reviews[1]["name"], "Reviewer 1");
    assert_eq!(reviews[1]["feedback"], "The limit is off by one.");
    assert!(text.contains("2. Reviewer 1: 7/10, below the threshold\nThe limit"));
    assert!(text.contains("run council_review again"), "{text}");
}

#[test]
fn an_error_fails_the_round_and_is_shown_without_credentials() {
    let token = format!("ghp_{}", "b".repeat(40));
    let mut panel = seats(2);
    panel[1].reviewer = CouncilReviewer::Harness {
        harness: HarnessKind::Acp,
        model: token.clone(),
        agent_id: Some(token.clone()),
    };
    let result = report(
        &panel,
        vec![
            scored(10, "Good."),
            Err(format!("Sign in again: {token} was refused")),
        ],
        1,
        &Redactor::new(),
    );
    let text = result.text_output();
    let round = result.structured_content.expect("structured");
    assert_eq!(round["passed"], false);
    assert_eq!(round["reviews"][1]["status"], "error");
    assert!(round["reviews"][1].get("score").is_none());
    assert!(text.contains("2. Reviewer 1: no review\nSign in again"));
    assert!(text.contains("tell the person"), "{text}");
    assert!(!text.contains(&token) && !round.to_string().contains(&token));

    let (_, round) = verdict(Vec::new(), 1);
    assert_eq!(round["passed"], false, "no reviewer is not a pass");
}

#[test]
fn only_the_asked_for_json_counts_as_a_review() {
    for reply in [
        r#"{"score": 10, "feedback": "ok"}"#,
        "```json\n{\"score\": 10, \"feedback\": \"ok\"}\n```",
        "\n```\n{\"score\": 10, \"feedback\": \"ok\"}\n```\n",
    ] {
        let review = read_review(reply).expect(reply);
        assert_eq!((review.score, review.feedback.as_str()), (10, "ok"));
    }
    assert_eq!(
        read_review(r#"{"score": 0, "feedback": "no"}"#).map(|review| review.score),
        Ok(0)
    );
    for reply in [
        "",
        "10/10, looks good",
        "Here it is: {\"score\": 10, \"feedback\": \"ok\"}",
        r#"{"score": 10, "feedback": "ok"} {"score": 1, "feedback": "no"}"#,
        r#"{"score": 10, "score": 1, "feedback": "ok"}"#,
        r#"{"score": 10, "feedback": "ok", "passed": true}"#,
        r#"{"score": 9.5, "feedback": "ok"}"#,
        r#"{"score": "10", "feedback": "ok"}"#,
        r#"{"score": 11, "feedback": "ok"}"#,
        r#"{"score": -1, "feedback": "ok"}"#,
        r#"{"score": 10, "feedback": " \n"}"#,
        r#"{"score": 10}"#,
        r#"{"feedback": "ok"}"#,
        r#"[10, "ok"]"#,
    ] {
        assert!(read_review(reply).is_err(), "{reply}");
        let (_, round) = verdict(vec![Ok(reply.to_owned())], 1);
        assert_eq!(round["passed"], false, "{reply}");
        assert_eq!(round["reviews"][0]["status"], "error", "{reply}");
    }
}

#[test]
fn a_full_council_of_long_reviews_fits_the_hub() {
    for sample in ["x", "界", "🦀", "\"\\\n", "\u{1}"] {
        let id = "🦀".repeat(rein_protocol::mcp::MAX_COUNCIL_FIELD_CHARS);
        let seats: Vec<Seat> = (0..rein_protocol::mcp::MAX_COUNCIL_REVIEWERS)
            .map(|_| Seat {
                name: clip(&id, NAME_BYTES).0,
                reviewer: CouncilReviewer::Harness {
                    harness: HarnessKind::Acp,
                    model: id.clone(),
                    agent_id: Some(id.clone()),
                },
            })
            .collect();
        let replies = seats
            .iter()
            .map(|_| scored(3, &format!("Start {}", sample.repeat(40_000))))
            .collect();
        let result = report(&seats, replies, 9, &Redactor::new());
        let structured = result.structured_content.as_ref().expect("structured");
        let size = serde_json::to_vec(structured).expect("json").len() + result.text_bytes();
        assert!(size <= PROVIDER_MAX_OUTPUT_BYTES, "{sample:?}: {size}");
        for review in structured["reviews"].as_array().expect("reviews") {
            let feedback = review["feedback"].as_str().expect("feedback");
            assert!(feedback.starts_with("Start ") && feedback.ends_with(CUT));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn seats_run_together_and_keep_their_order() {
    let started = tokio::time::Instant::now();
    let replies = convene(&seats(3), &context(), |_, reviewer| async move {
        let CouncilReviewer::Generator { generator_id } = reviewer else {
            panic!("a generator seat");
        };
        // The first seat answers last.
        let wait = match generator_id.as_str() {
            "tg_0" => 30,
            "tg_1" => 20,
            _ => 10,
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
        Ok(generator_id.to_string())
    })
    .await
    .expect("replies");
    assert_eq!(
        replies,
        ["tg_0", "tg_1", "tg_2"].map(|id| Ok::<_, String>(id.to_owned()))
    );
    assert!(started.elapsed() < Duration::from_secs(31));
}

#[tokio::test(start_paused = true)]
async fn a_silent_seat_times_out_and_the_others_still_count() {
    let replies = convene(&seats(2), &context(), |_, reviewer| async move {
        if reviewer == generator("tg_0") {
            std::future::pending::<()>().await;
        }
        scored(10, "Good.")
    })
    .await
    .expect("replies");
    let (text, round) = verdict(replies, 8);
    assert_eq!(round["passed"], false);
    assert_eq!(round["reviews"][0]["status"], "error");
    assert_eq!(round["reviews"][1]["status"], "passed");
    assert!(text.contains("did not answer within 50 seconds"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_call_lets_every_seat_stop_its_work() {
    let context = context();
    let stopped = AtomicUsize::new(0);
    let stopped = &stopped;
    let seats = seats(3);
    let round = convene(&seats, &context, |own, _| async move {
        own.cancel.cancelled().await;
        stopped.fetch_add(1, Ordering::SeqCst);
        Err("cancelled".into())
    });
    let (result, ()) = tokio::join!(round, async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        context.cancel.cancel();
    });
    assert_eq!(result.expect_err("cancelled"), ToolError::cancelled());
    assert_eq!(stopped.load(Ordering::SeqCst), 3);

    let asked = convene(&seats, &context, |_, _| async move {
        stopped.fetch_add(1, Ordering::SeqCst);
        scored(10, "Good.")
    })
    .await;
    assert!(asked.is_err(), "a cancelled call asks no one");
    assert_eq!(stopped.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn dropping_the_call_cancels_what_a_seat_left_running() {
    let context = context();
    let seats = seats(1);
    let left = std::sync::Mutex::new(None);
    let kept = &left;
    let round = convene(&seats, &context, |own, _| async move {
        *kept.lock().expect("lock") = Some(own.cancel.clone());
        std::future::pending().await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(10), round)
            .await
            .is_err()
    );
    let token = left.lock().expect("lock").take().expect("the seat started");
    assert!(token.is_cancelled());
    assert!(!context.cancel.is_cancelled(), "only the seat's own token");
}
