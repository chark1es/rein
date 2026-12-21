//! OpenCode's instruction entry (ADR-244), against a fake `opencode serve`.
//!
//! The paths and the 204 answer are the ones VT-3 recorded on OpenCode
//! 2.6.4: `PUT /api/experimental/session/{id}/instructions/entries/rein`
//! with `{"value": block}`.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{OpenCodeParser, handshake, instruction_channel, refresh_entry};
use crate::{HarnessEvent, InstructionsVia, StableInstructions};

const ENTRY: &str = "/api/experimental/session/ses_new/instructions/entries/rein";

/// A fake server that opens `ses_new` (or finds `ses_old`) and answers the
/// entry PUT with `entry_status`.
async fn server(entry_status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/session"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"id": "ses_new"}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/session/ses_old"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"id": "ses_old"}})))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex("^/api/session/ses_[a-z]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(
            "^/api/experimental/session/[^/]+/instructions/entries/[^/]+$",
        ))
        .respond_with(ResponseTemplate::new(entry_status))
        .mount(&server)
        .await;
    server
}

struct Opened {
    applied: bool,
    events: Vec<HarnessEvent>,
    requests: Vec<(String, String, Value)>,
}

async fn open(
    server: &MockServer,
    block: Option<StableInstructions>,
    resume: Option<&str>,
    version: &str,
) -> Opened {
    let mut spec = crate::test_spec();
    spec.mcp_endpoint = None;
    spec.stable_instructions = block;
    spec.resume_id = resume.map(str::to_owned);
    let parser = Arc::new(Mutex::new(OpenCodeParser::new()));
    let (events_tx, mut events_rx) = mpsc::channel(16);
    let applied = handshake(
        &reqwest::Client::new(),
        &server.uri(),
        "test-password",
        &spec,
        instruction_channel(&spec, version),
        &parser,
        &events_tx,
    )
    .await
    .expect("handshake");
    drop(events_tx);
    let mut events = Vec::new();
    while let Some(event) = events_rx.recv().await {
        events.push(event);
    }
    let requests = server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|request| {
            (
                request.method.to_string(),
                request.url.path().to_owned(),
                serde_json::from_slice(&request.body).unwrap_or(Value::Null),
            )
        })
        .collect();
    Opened {
        applied,
        events,
        requests,
    }
}

fn block(text: &str) -> StableInstructions {
    StableInstructions {
        text: text.into(),
        fp: "fp-oc".into(),
    }
}

fn puts(opened: &Opened) -> Vec<&(String, String, Value)> {
    opened
        .requests
        .iter()
        .filter(|(method, path, _)| method == "PUT" && path.contains("/instructions/"))
        .collect()
}

fn delivered(opened: &Opened) -> Vec<(String, InstructionsVia)> {
    opened
        .events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::InstructionsDelivered { fp, via } => Some((fp.clone(), *via)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn nothing_configured_puts_no_entry() {
    let server = server(204).await;
    let opened = open(&server, None, None, "2.6.4").await;
    assert!(!opened.applied);
    assert!(puts(&opened).is_empty());
    assert!(delivered(&opened).is_empty());
}

#[tokio::test]
async fn a_block_goes_to_the_rein_entry_on_session_open() {
    let server = server(204).await;
    let opened = open(
        &server,
        Some(block("<rein_core>x</rein_core>")),
        None,
        "2.6.4",
    )
    .await;
    assert!(opened.applied);
    let puts = puts(&opened);
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].1, ENTRY);
    assert_eq!(puts[0].2, json!({"value": "<rein_core>x</rein_core>"}));
    assert_eq!(
        delivered(&opened),
        [("fp-oc".to_owned(), InstructionsVia::Channel)]
    );
    assert!(
        opened
            .requests
            .iter()
            .all(|(_, _, body)| body.get("system").is_none()),
        "a per-prompt system field is never sent"
    );
}

#[tokio::test]
async fn a_resumed_session_gets_its_entry_again_even_when_the_block_emptied() {
    // The daemon hands a non-meaningful block (rein core alone) to a
    // conversation that already holds one; putting it replaces the layers.
    let server = server(204).await;
    let opened = open(
        &server,
        Some(block("<rein_core>only</rein_core>")),
        Some("ses_old"),
        "2.7.0",
    )
    .await;
    assert!(opened.applied);
    let puts = puts(&opened);
    assert_eq!(puts.len(), 1);
    assert_eq!(
        puts[0].1,
        "/api/experimental/session/ses_old/instructions/entries/rein"
    );
    assert_eq!(puts[0].2["value"], "<rein_core>only</rein_core>");
    assert!(
        opened
            .requests
            .iter()
            .all(|(method, _, _)| method != "DELETE"),
        "the entry is replaced, never deleted"
    );
}

#[tokio::test]
async fn a_missing_route_or_a_refusal_keeps_the_in_message_path() {
    for status in [404, 400, 500] {
        let server = server(status).await;
        let opened = open(&server, Some(block("B")), None, "2.6.4").await;
        assert!(!opened.applied, "{status}");
        assert_eq!(puts(&opened).len(), 1);
        assert!(delivered(&opened).is_empty());
    }
}

#[tokio::test]
async fn an_older_opencode_is_not_asked() {
    let server = server(204).await;
    let opened = open(&server, Some(block("B")), None, "2.6.3").await;
    assert!(!opened.applied);
    assert!(puts(&opened).is_empty());
}

/// Council A A8: an edit mid-session puts the entry again (WP05), once per
/// change; a failed PUT leaves the entry's record alone.
#[tokio::test]
async fn an_edit_mid_session_puts_the_entry_again_once() {
    let accepting = server(204).await;
    let http = reqwest::Client::new();
    let mut entry = Some("fp-oc".to_owned());
    let same = refresh_entry(
        &http,
        &accepting.uri(),
        "test-password",
        "ses_new",
        &mut entry,
        &block("B"),
    )
    .await;
    assert_eq!(same, Some(false), "the entry already holds this block");
    let edited = StableInstructions {
        text: "<rein_core>edited</rein_core>".into(),
        fp: "fp-edited".into(),
    };
    let taken = refresh_entry(
        &http,
        &accepting.uri(),
        "test-password",
        "ses_new",
        &mut entry,
        &edited,
    )
    .await;
    assert_eq!(taken, Some(true));
    assert_eq!(entry.as_deref(), Some("fp-edited"));
    let requests = accepting.received_requests().await.unwrap_or_default();
    let puts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].url.path(), ENTRY);
    let body: Value = serde_json::from_slice(&puts[0].body).unwrap();
    assert_eq!(body, json!({"value": "<rein_core>edited</rein_core>"}));

    let refusing = server(404).await;
    let mut kept = Some("fp-oc".to_owned());
    let failed = refresh_entry(
        &http,
        &refusing.uri(),
        "test-password",
        "ses_new",
        &mut kept,
        &edited,
    )
    .await;
    assert_eq!(failed, None);
    assert_eq!(kept.as_deref(), Some("fp-oc"));
}
