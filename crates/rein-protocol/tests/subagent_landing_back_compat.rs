//! `SubagentResult::landing` (ADR-279) against older and newer peers.

use rein_protocol::{SubagentLanding, SubagentLandingState, SubagentResult};
use serde_json::json;

#[test]
fn a_result_without_a_landing_reads_and_writes_as_before() {
    let result: SubagentResult = serde_json::from_value(json!({
        "text": "done", "usage": serde_json::to_value(rein_protocol::Usage::default()).unwrap(),
        "files_changed": [], "error": null
    }))
    .unwrap();
    assert_eq!(result.landing, None);
    let wire = serde_json::to_value(result).unwrap();
    assert!(wire.get("landing").is_none());
}

#[test]
fn an_unknown_landing_state_is_not_an_error() {
    let landing: SubagentLanding =
        serde_json::from_value(json!({"state": "teleported", "extra": 1})).unwrap();
    assert_eq!(landing.state, SubagentLandingState::Unknown);
    assert_eq!(
        serde_json::to_value(SubagentLandingState::LeftBehind).unwrap(),
        json!("left_behind")
    );
}
