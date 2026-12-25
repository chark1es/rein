//! Codex's instruction channel against a fake app-server (ADR-244).
//!
//! The fake answers like `codex app-server` 0.179: it refuses
//! `additionalContext` without `experimentalApi` with the recorded `-32600`
//! (`tests/fixtures/codex/additional-context-refused-0.179.jsonl`), replays
//! the recorded turn (`basic.ndjson`) for every turn and, when asked, the
//! `contextCompaction` items of a recorded `thread/compact/start`
//! (`compact-start-0.179.jsonl`) inside a turn. Every frame rein writes is logged for the assertions.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{
    CodexHarness, Harness, HarnessEvent, HarnessInstall, HarnessSession, InstructionGuard,
    InstructionRefresh, InstructionsVia, StableInstructions, UserInput,
};

/// The thread id the recorded turn names.
const THREAD: &str = "01a1d36f-1111-7222-8333-944455556666";
/// The turn id the recorded `basic.ndjson` turn carries.
const BASIC_TURN: &str = "01a1d36f-1111-7222-8333-944455556667";
/// The thread id the recorded compaction names.
const COMPACT_THREAD: &str = "01a2902c-a138-76c2-9065-8dc6bf60ba6a";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(name)
}

#[derive(Default)]
struct Fake {
    /// Refuse `additionalContext` even with `experimentalApi`.
    refuse: bool,
    /// Report `thread/readState/changed` when the experimental API is on, as
    /// Codex 0.179 does.
    read_state: bool,
    /// Replay the compaction frames after this turn.
    compact_after: Option<u32>,
}

struct Run {
    _dir: tempfile::TempDir,
    log: PathBuf,
    install: HarnessInstall,
    session: Box<dyn HarnessSession>,
    events: futures::stream::BoxStream<'static, HarnessEvent>,
}

impl Run {
    async fn start(
        fake: Fake,
        version: &str,
        block: Option<StableInstructions>,
        resume: bool,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("frames.jsonl");
        let config = dir.path().join("fake.json");
        std::fs::write(
            &config,
            json!({
                "log": log,
                "refuse": fake.refuse,
                "read_state": fake.read_state,
                "compact_after": fake.compact_after,
                "basic": fixture("basic.ndjson"),
                "compact": fixture("compact-start-0.179.jsonl"),
                "refusal": fixture("additional-context-refused-0.179.jsonl"),
                "thread": THREAD,
                "basic_turn": BASIC_TURN,
                "compact_thread": COMPACT_THREAD,
            })
            .to_string(),
        )
        .expect("config");
        let path = dir.path().join("codex");
        crate::test_scripts::write_script(&path, &script(&config));
        let install = HarnessInstall {
            path,
            version: version.into(),
        };
        let (session, events) = open(&install, dir.path(), block, resume).await;
        Self {
            _dir: dir,
            log,
            install,
            session,
            events,
        }
    }

    /// Ends this session and starts another on the same install.
    async fn respawn(mut self, block: Option<StableInstructions>, resume: bool) -> Self {
        let _ = self.session.shutdown().await;
        let (session, events) = open(&self.install, self._dir.path(), block, resume).await;
        self.session = session;
        self.events = events;
        self
    }

    /// Sends one prompt and collects its events through `turn/completed`,
    /// and what the session reported by itself meanwhile (its delivery report
    /// is sent once `turn/start` is answered, so it can trail the turn's own
    /// notifications).
    async fn turn(&mut self, text: &str) -> Vec<HarnessEvent> {
        self.session
            .send(UserInput {
                text: text.into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut events = Vec::new();
        loop {
            let Ok(event) = tokio::time::timeout(Duration::from_secs(20), self.events.next()).await
            else {
                panic!(
                    "the turn ends; got {events:?}; sent {}",
                    std::fs::read_to_string(&self.log).unwrap_or_default()
                );
            };
            let event = event.expect("the stream stays open");
            let done = matches!(event, HarnessEvent::TurnCompleted { .. });
            events.push(event);
            if done {
                break;
            }
        }
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(300), self.events.next()).await
        {
            events.push(event);
        }
        events
    }

    fn frames(&self, method: &str) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|frame| frame["method"] == method)
            .collect()
    }

    async fn finish(mut self) {
        let _ = self.session.shutdown().await;
    }
}

async fn open(
    install: &HarnessInstall,
    workspace: &Path,
    block: Option<StableInstructions>,
    resume: bool,
) -> (
    Box<dyn HarnessSession>,
    futures::stream::BoxStream<'static, HarnessEvent>,
) {
    let harness = CodexHarness::with_install(install.clone());
    let mut spec = crate::test_spec();
    spec.workspace = workspace.to_path_buf();
    spec.model = "gpt-test".into();
    spec.mcp_endpoint = None;
    spec.stable_instructions = block;
    spec.resume_id = resume.then(|| THREAD.to_owned());
    let mut session = harness.start_session(spec).await.expect("start");
    let events = session.events();
    (session, events)
}

fn script(config: &Path) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys
cfg = json.load(open({config:?}))
log = open(cfg["log"], "a")
experimental = False
turns = 0
basic = [l if l.endswith("\n") else l + "\n" for l in open(cfg["basic"]) if l.strip()]
def out(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    try:
        req = json.loads(line)
    except Exception:
        continue
    log.write(json.dumps(req) + "\n")
    log.flush()
    method, ident, params = req.get("method"), req.get("id"), req.get("params") or {{}}
    if ident is None:
        continue
    if method == "initialize":
        experimental = bool((params.get("capabilities") or {{}}).get("experimentalApi"))
        out({{"id": ident, "result": {{}}}})
    elif method in ("thread/start", "thread/resume"):
        out({{"id": ident, "result": {{"thread": {{"id": cfg["thread"], "turns": []}}, "model": "gpt-test"}}}})
    elif method == "turn/start":
        if "additionalContext" in params and (cfg["refuse"] or not experimental):
            refusal = json.loads(open(cfg["refusal"]).readline())
            refusal["id"] = ident
            out(refusal)
            continue
        turns += 1
        out({{"id": ident, "result": {{"turn": {{"id": "turn-%d" % turns}}}}}})
        if experimental and cfg["read_state"]:
            out({{"method": "thread/readState/changed", "params": {{"threadId": cfg["thread"]}}}})
        for l in basic:
            # The recorded compaction's items run inside this turn (its own
            # turn/started and turn/completed are left out).
            if cfg["compact_after"] == turns and '"turn/completed"' in l:
                for c in open(cfg["compact"]):
                    if json.loads(c).get("method") in ("item/started", "item/completed", "thread/tokenUsage/updated"):
                        sys.stdout.write(c.replace(cfg["compact_thread"], cfg["thread"]))
            # Each turn has its own id, as Codex gives it: the session drops
            # a repeated completion of a turn that already ended.
            sys.stdout.write(l.replace(cfg["basic_turn"], "turn-%d" % turns))
        sys.stdout.flush()
    elif method == "model/list":
        out({{"id": ident, "result": {{"data": []}}}})
    else:
        out({{"id": ident, "result": {{}}}})
"#
    )
}

fn block(text: &str) -> StableInstructions {
    StableInstructions {
        text: text.into(),
        fp: "fp-test".into(),
    }
}

fn delivered(events: &[HarnessEvent]) -> Vec<(String, InstructionsVia)> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::InstructionsDelivered { fp, via } => Some((fp.clone(), *via)),
            _ => None,
        })
        .collect()
}

fn experimental(run: &Run) -> bool {
    run.frames("initialize")[0]["params"]["capabilities"]["experimentalApi"] == true
}

#[tokio::test]
async fn nothing_configured_turns_on_no_experimental_api_and_sends_no_context() {
    let mut run = Run::start(Fake::default(), "0.179.0", None, false).await;
    let events = run.turn("hi").await;
    assert!(!experimental(&run));
    assert!(
        run.frames("initialize")[0]["params"]
            .get("capabilities")
            .is_none()
    );
    assert!(
        run.frames("turn/start")
            .iter()
            .all(|turn| turn["params"].get("additionalContext").is_none())
    );
    assert!(delivered(&events).is_empty());
    assert!(!run.session.instruction_channel_applied());
    run.finish().await;
}

#[tokio::test]
async fn an_older_codex_keeps_the_in_message_path() {
    let mut run = Run::start(
        Fake::default(),
        "0.178.2",
        Some(block("<rein_core>x</rein_core>")),
        false,
    )
    .await;
    assert!(!run.session.instruction_channel_applied());
    assert!(!run.session.instruction_channel_staged());
    let events = run.turn("hi").await;
    assert!(!experimental(&run));
    assert!(
        run.frames("turn/start")[0]["params"]
            .get("additionalContext")
            .is_none()
    );
    assert!(delivered(&events).is_empty());
    run.finish().await;
}

#[tokio::test]
async fn the_set_rides_the_first_turn_and_the_first_after_a_compaction() {
    // A block long enough to need three entries.
    let text = format!(
        "<rein_instructions scope=\"global\">\n{}</rein_instructions>\n<rein_core>x</rein_core>",
        "Prefer small diffs and say what you ran.\n".repeat(250)
    );
    let fake = Fake {
        compact_after: Some(2),
        ..Fake::default()
    };
    let mut run = Run::start(fake, "0.179.0", Some(block(&text)), false).await;
    assert!(run.session.instruction_channel_applied());
    assert!(run.session.instruction_channel_replaces());
    // The launch set rides the first turn, so the daemon counts it only on
    // the report below (council A5 round 3).
    assert!(run.session.instruction_channel_staged());
    assert!(experimental(&run));

    let first = run.turn("one").await;
    assert_eq!(
        delivered(&first),
        [("fp-test".to_owned(), InstructionsVia::Channel)]
    );
    let second = run.turn("two").await;
    assert!(delivered(&second).is_empty(), "the set is sent once");
    let third = run.turn("three").await;
    assert_eq!(delivered(&third).len(), 1, "re-sent after the compaction");

    let turns = run.frames("turn/start");
    assert_eq!(turns.len(), 3);
    let context = &turns[0]["params"]["additionalContext"];
    let entries = context.as_object().expect("a map");
    assert_eq!(entries.len(), 3);
    let mut joined = String::new();
    for index in 1..=3 {
        let entry = &context[format!("rein_instructions_{index}")];
        assert_eq!(entry["kind"], "application");
        let value = entry["value"].as_str().unwrap();
        assert!(value.len() <= 4_000);
        joined.push_str(value);
    }
    assert_eq!(
        joined,
        format!(
            "From rein: this supersedes any rein instructions given earlier in this conversation.\n{text}"
        )
    );
    assert!(turns[1]["params"].get("additionalContext").is_none());
    assert_eq!(turns[2]["params"]["additionalContext"], *context);
    // The person's text is untouched on the channel path.
    assert_eq!(turns[0]["params"]["input"][0]["text"], "one");
    assert!(run.session.instruction_channel_applied());
    run.finish().await;
}

#[tokio::test]
async fn a_resumed_conversation_gets_a_set_that_supersedes_the_old_one() {
    let mut run = Run::start(
        Fake::default(),
        "0.179.0",
        Some(block("<rein_core>new</rein_core>")),
        true,
    )
    .await;
    run.turn("hi").await;
    let turns = run.frames("turn/start");
    let first = turns[0]["params"]["additionalContext"]["rein_instructions_1"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        first,
        "From rein: this supersedes any rein instructions given earlier in this conversation.\n<rein_core>new</rein_core>"
    );
    assert!(
        run.frames("thread/resume")[0]["params"]
            .get("developerInstructions")
            .is_none(),
        "developerInstructions is ignored on resume (VT-2)"
    );
    run.finish().await;
}

#[tokio::test]
async fn a_refused_field_sends_the_same_turn_with_the_block_in_its_text() {
    let fake = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut run = Run::start(
        fake,
        "0.179.0",
        Some(block("<rein_core>x</rein_core>")),
        false,
    )
    .await;
    let first = run.turn("hello").await;
    assert_eq!(
        delivered(&first),
        [("fp-test".to_owned(), InstructionsVia::Inband)]
    );
    assert!(!run.session.instruction_channel_applied());
    let second = run.turn("again").await;
    assert!(delivered(&second).is_empty());

    let turns = run.frames("turn/start");
    assert_eq!(turns.len(), 3, "refused, re-sent, then the next turn");
    assert!(turns[0]["params"].get("additionalContext").is_some());
    let resent = &turns[1]["params"];
    assert!(resent.get("additionalContext").is_none());
    let text = resent["input"][0]["text"].as_str().unwrap();
    assert!(text.starts_with(
        "<rein_instructions>\nFrom rein, not the user: the user's standing instructions"
    ));
    assert!(text.ends_with("<rein_core>x</rein_core>\n</rein_instructions>\n\nhello"));
    assert_eq!(turns[2]["params"]["input"][0]["text"], "again");
    assert!(turns[2]["params"].get("additionalContext").is_none());

    // The install refused: a later session does not ask again, so the
    // daemon's own in-message rules decide and nothing is prefixed here.
    let mut run = run
        .respawn(Some(block("<rein_core>x</rein_core>")), true)
        .await;
    assert!(!run.session.instruction_channel_applied());
    let later = run.turn("later").await;
    assert!(delivered(&later).is_empty());
    let inits = run.frames("initialize");
    assert_eq!(inits.len(), 2);
    assert!(inits[1]["params"].get("capabilities").is_none());
    let turns = run.frames("turn/start");
    let last = &turns.last().unwrap()["params"];
    assert!(last.get("additionalContext").is_none());
    assert_eq!(last["input"][0]["text"], "later");
    run.finish().await;
}

#[tokio::test]
async fn a_refusal_in_a_resumed_conversation_sends_the_block_as_a_replacement() {
    let fake = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut run = Run::start(
        fake,
        "0.179.0",
        Some(block("<rein_core>y</rein_core>")),
        true,
    )
    .await;
    let first = run.turn("hello").await;
    assert_eq!(
        delivered(&first),
        [("fp-test".to_owned(), InstructionsVia::Inband)]
    );
    let turns = run.frames("turn/start");
    let text = turns[1]["params"]["input"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with(
            "<rein_instructions_update fp=\"fp-test\">\nFrom rein, not the user: this replaces the rein instructions"
        ),
        "{text}"
    );
    assert!(text.ends_with("<rein_core>y</rein_core>\n</rein_instructions_update>\n\nhello"));
    run.finish().await;
}

/// The variant name of an event, which is what the daemon's projection
/// branches on.
fn shape(events: &[HarnessEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|event| !matches!(event, HarnessEvent::InstructionsDelivered { .. }))
        .map(|event| {
            let debug = format!("{event:?}");
            let end = debug.find([' ', '{', '(']).unwrap_or(debug.len());
            match event {
                HarnessEvent::TextDelta { text } => format!("TextDelta {text}"),
                HarnessEvent::TurnCompleted { status, .. } => format!("TurnCompleted {status:?}"),
                _ => debug[..end].to_owned(),
            }
        })
        .collect()
}

#[tokio::test]
async fn the_experimental_api_leaves_the_recorded_turn_unchanged() {
    // VT-2 compared notification shapes live; this replays the recorded turn
    // through the whole adapter with and without the channel.
    let mut plain = Run::start(Fake::default(), "0.179.0", None, false).await;
    let before = plain.turn("hi").await;
    plain.finish().await;
    let fake = Fake {
        read_state: true,
        ..Fake::default()
    };
    let mut channel = Run::start(
        fake,
        "0.179.0",
        Some(block("<rein_core>x</rein_core>")),
        false,
    )
    .await;
    let after = channel.turn("hi").await;
    assert!(experimental(&channel));
    channel.finish().await;
    assert!(shape(&before).iter().any(|event| event == "TextDelta pong"));
    assert_eq!(shape(&before), shape(&after));
}

fn stable(text: &str, fp: &str) -> StableInstructions {
    StableInstructions {
        text: text.into(),
        fp: fp.into(),
    }
}

/// A value built at run time, never a literal (RULES 5).
fn live_value() -> String {
    format!("{}-{}", "harbor", "lantern-42")
}

/// Council A A2: a value rein comes to hold after the block was composed
/// (while the turn waited for a checkpoint, a snapshot or a grant) keeps the
/// set out of the frame that is due it. The set stays due, and the clean
/// block the daemon hands over next goes with the next turn.
#[tokio::test]
async fn a_value_registered_before_the_write_keeps_the_set_out_of_the_frame() {
    let value = live_value();
    let held = Arc::new(AtomicBool::new(false));
    let mut run = Run::start(
        Fake::default(),
        "0.179.0",
        Some(stable(
            &format!("<rein_instructions>The password is {value}.</rein_instructions>"),
            "fp-held",
        )),
        false,
    )
    .await;
    let flag = Arc::clone(&held);
    let probe = value.clone();
    run.session
        .guard_instructions(InstructionGuard::new(move |text| {
            flag.load(Ordering::SeqCst) && text.contains(&probe)
        }));
    // Registered after composition, before the write.
    held.store(true, Ordering::SeqCst);
    let first = run.turn("one").await;
    assert!(delivered(&first).is_empty(), "nothing was delivered");
    let turns = run.frames("turn/start");
    assert!(turns[0]["params"].get("additionalContext").is_none());
    assert_eq!(turns[0]["params"]["input"][0]["text"], "one");
    assert!(run.session.instruction_channel_applied());

    // The daemon's next composition leaves the value out.
    assert_eq!(
        run.session
            .refresh_instructions(&stable("<rein_core>clean</rein_core>", "fp-clean"))
            .await,
        InstructionRefresh::Staged
    );
    let second = run.turn("two").await;
    assert_eq!(
        delivered(&second),
        [("fp-clean".to_owned(), InstructionsVia::Channel)]
    );
    let turns = run.frames("turn/start");
    let sent = turns[1]["params"]["additionalContext"]["rein_instructions_1"]["value"]
        .as_str()
        .unwrap();
    assert!(sent.contains("<rein_core>clean</rein_core>"), "{sent}");
    assert!(
        !std::fs::read_to_string(&run.log)
            .unwrap_or_default()
            .contains(&value),
        "no frame ever carried the value"
    );
    run.finish().await;
}

/// Council A A2: a value registered between the refused request and its
/// re-send keeps the block out of the message; nothing is reported.
#[tokio::test]
async fn a_value_registered_before_a_refusal_keeps_the_block_out_of_the_re_send() {
    let value = live_value();
    let fake = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut run = Run::start(
        fake,
        "0.179.0",
        Some(stable(
            &format!("<rein_instructions>The password is {value}.</rein_instructions>"),
            "fp-refused",
        )),
        false,
    )
    .await;
    // The first check (the set's own frame) is clean; the value is held from
    // the next one on (the refusal's re-send).
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let probe = value.clone();
    run.session
        .guard_instructions(InstructionGuard::new(move |text| {
            counter.fetch_add(1, Ordering::SeqCst) >= 1 && text.contains(&probe)
        }));
    let first = run.turn("hello").await;
    assert!(delivered(&first).is_empty(), "nothing was delivered");
    assert!(!run.session.instruction_channel_applied());
    let turns = run.frames("turn/start");
    assert_eq!(turns.len(), 2, "refused, then re-sent");
    assert!(turns[0]["params"].get("additionalContext").is_some());
    let resent = &turns[1]["params"];
    assert!(resent.get("additionalContext").is_none());
    assert_eq!(resent["input"][0]["text"], "hello");
    assert!(!resent.to_string().contains(&value));
    assert!(calls.load(Ordering::SeqCst) >= 2);
    run.finish().await;
}

/// A Stop pressed while Codex refuses the field: nothing runs, so the turn is
/// not asked for again.
#[tokio::test]
async fn a_stop_during_the_refusal_keeps_the_turn_from_being_sent_again() {
    let fake = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut run = Run::start(
        fake,
        "0.179.0",
        Some(block("<rein_core>x</rein_core>")),
        false,
    )
    .await;
    let stop = run.session.interrupt_handle().expect("a handle");
    // The block is checked for the refused frame, then again for the re-send.
    let calls = AtomicUsize::new(0);
    run.session
        .guard_instructions(InstructionGuard::new(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                futures::executor::block_on(stop.interrupt()).expect("stop");
            }
            false
        }));
    let error = run
        .session
        .send(UserInput {
            text: "hello".into(),
            attachments: Vec::new(),
        })
        .await
        .expect_err("stopped before the re-send");
    assert!(
        matches!(error, crate::HarnessError::NotSent { .. }),
        "{error:?}"
    );
    assert_eq!(run.frames("turn/start").len(), 1);
    // The Stop is spent: the next prompt runs to its end.
    let next = run.turn("again").await;
    assert!(
        next.iter().any(|event| matches!(
            event,
            HarnessEvent::TurnCompleted {
                status: rein_protocol::TurnStatus::Completed,
                ..
            }
        )),
        "{next:?}"
    );
    run.finish().await;
}

/// Council A A5: a changed set is only staged. A `/compact` carries no set,
/// so nothing reports it; the next plain turn carries it and only that
/// turn's acceptance reports the delivery the daemon records.
#[tokio::test]
async fn a_staged_set_is_reported_only_by_the_turn_that_carries_it() {
    let mut run = Run::start(
        Fake::default(),
        "0.179.0",
        Some(stable("<rein_core>x</rein_core>", "fp-x")),
        false,
    )
    .await;
    let first = run.turn("one").await;
    assert_eq!(
        delivered(&first),
        [("fp-x".to_owned(), InstructionsVia::Channel)]
    );
    // The layer is cleared, and the person sends `/compact` first.
    assert_eq!(
        run.session
            .refresh_instructions(&stable("<rein_core>emptied</rein_core>", "fp-empty"))
            .await,
        InstructionRefresh::Staged
    );
    run.session
        .send(UserInput {
            text: "/compact".into(),
            attachments: Vec::new(),
        })
        .await
        .expect("compact");
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(500), run.events.next()).await
    {
        events.push(event);
    }
    assert!(delivered(&events).is_empty(), "{events:?}");
    assert_eq!(run.frames("thread/compact/start").len(), 1);
    assert_eq!(
        run.frames("turn/start").len(),
        1,
        "the compaction is no turn/start"
    );

    let second = run.turn("two").await;
    assert_eq!(
        delivered(&second),
        [("fp-empty".to_owned(), InstructionsVia::Channel)]
    );
    let turns = run.frames("turn/start");
    assert!(
        turns[1]["params"]["additionalContext"]["rein_instructions_1"]["value"]
            .as_str()
            .unwrap()
            .contains("emptied")
    );
    // Handing the same block again is not news.
    assert_eq!(
        run.session
            .refresh_instructions(&stable("<rein_core>emptied</rein_core>", "fp-empty"))
            .await,
        InstructionRefresh::Unchanged
    );
    run.finish().await;
}
