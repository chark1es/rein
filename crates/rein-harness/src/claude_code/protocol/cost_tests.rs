//! A turn's cost is what the turn spent, not the process's running total.
//!
//! Claude Code's `total_cost_usd` on a `result` is the cost tracker of the
//! whole CLI process (and, from 2.1.280 on, of the resumed session), while
//! `usage` covers the one turn (t3code #44311). The parser reports only the
//! ledger's growth since the previous result.

use super::*;

/// One `result` frame with a given running total and turn usage.
fn result(total: f64, cache_read: u64) -> String {
    format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"duration_ms":1000,"num_turns":1,"total_cost_usd":{total},"usage":{{"input_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":{cache_read},"output_tokens":20}}}}"#
    )
}

fn init(version: Option<&str>) -> String {
    match version {
        Some(version) => format!(
            r#"{{"type":"system","subtype":"init","session_id":"sess-cost","model":"m","claude_code_version":"{version}"}}"#
        ),
        None => r#"{"type":"system","subtype":"init","session_id":"sess-cost","model":"m"}"#.into(),
    }
}

/// The cost each completed turn carried, in micro-dollars, and the cost its
/// `Usage` event (if any) carried.
fn turn_costs(parser: &mut ClaudeStreamParser, lines: &[String]) -> Vec<u64> {
    let mut costs = Vec::new();
    for line in lines {
        for event in parser.push_line(line) {
            if let HarnessEvent::TurnCompleted { usage, .. } = event {
                costs.push(usage.cost_micros);
            }
        }
    }
    costs
}

fn usage_event_costs(parser: &mut ClaudeStreamParser, line: &str) -> (Vec<u64>, Option<u64>) {
    let events = parser.push_line(line);
    let usage = events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::Usage { usage } => Some(usage.cost_micros),
            _ => None,
        })
        .collect();
    let completed = events.iter().find_map(|event| match event {
        HarnessEvent::TurnCompleted { usage, .. } => Some(usage.cost_micros),
        _ => None,
    });
    (usage, completed)
}

/// t3code's recorded `claude_background_task_wake` transcript: three results
/// from one process, each `total_cost_usd` the running total.
#[test]
fn each_turn_in_one_process_costs_only_what_it_added() {
    let mut parser = ClaudeStreamParser::new();
    let lines = [
        init(Some("2.1.111")),
        result(0.1019085, 61_295),
        result(0.1150302, 36_949),
        result(0.1264383, 37_267),
    ];
    let costs = turn_costs(&mut parser, &lines);
    // 101,909 + 13,121 + 11,408 = 126,438: the thread's sum is the last total.
    assert_eq!(costs, vec![101_909, 13_121, 11_408]);
    assert_eq!(costs.iter().sum::<u64>(), 126_438);
    assert_eq!(
        parser.last_turn().map(|turn| turn.cost_micros),
        Some(11_408)
    );
}

/// The `Usage` event a result raises (when the turn's tokens were not
/// streamed) carries the same per-turn cost as the completion.
#[test]
fn the_results_usage_event_carries_the_turns_own_cost() {
    let mut parser = ClaudeStreamParser::new();
    parser.push_line(&init(None));
    assert_eq!(
        usage_event_costs(&mut parser, &result(0.25, 10)),
        (vec![250_000], Some(250_000))
    );
    assert_eq!(
        usage_event_costs(&mut parser, &result(0.30, 10)),
        (vec![50_000], Some(50_000))
    );
}
