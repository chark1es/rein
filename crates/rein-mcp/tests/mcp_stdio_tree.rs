//! Stopping a stdio MCP server ends everything it started (ADR-224, Linux).
//!
//! `npx -y @x/server` runs npm, which runs the real `node` server; killing
//! npm alone left `node` running, reparented to init, after every stop,
//! restart and settings change. The fixture plays that part: it starts a
//! long `sleep` and the test checks the `sleep` is gone after the stop. Its
//! own binary, because the ledger it installs is process-wide.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_mcp::upstream::stdio::{self, ProcessLedger};
use rein_mcp::upstream::{UpstreamEvent, UpstreamLimits};
use serde_json::json;

#[derive(Default)]
struct Recorded {
    live: Mutex<Vec<(u64, u32, String)>>,
    removed: Mutex<Vec<u64>>,
}

impl ProcessLedger for Recorded {
    fn record(&self, pid: u32, marker: &str) -> Option<u64> {
        let mut live = self.live.lock().unwrap();
        let key = live.len() as u64;
        live.push((key, pid, marker.to_owned()));
        Some(key)
    }

    fn remove(&self, key: u64) {
        self.removed.lock().unwrap().push(key);
    }
}

/// Whether `pid` still runs: there, and not a zombie waiting for init.
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z'))
    })
}

fn environment(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/environ"))
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .map(|entry| String::from_utf8_lossy(entry).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn stopping_a_server_ends_the_processes_it_started() {
    let ledger = Arc::new(Recorded::default());
    assert!(stdio::set_process_ledger(ledger.clone()));
    let (events, _) = tokio::sync::broadcast::channel::<UpstreamEvent>(16);
    let connected = stdio::connect(
        "fixture",
        env!("CARGO_BIN_EXE_mcp-fixture"),
        &[],
        None,
        &BTreeMap::new(),
        &UpstreamLimits::default(),
        events,
    )
    .await
    .expect("the fixture starts");
    let upstream = connected.upstream;

    let result = upstream
        .request(
            "tools/call",
            json!({"name": "spawn_grandchild", "arguments": {}}),
            Duration::from_secs(10),
        )
        .await
        .expect("the fixture answers");
    let grandchild: u32 = result["content"][0]["text"]
        .as_str()
        .and_then(|text| text.parse().ok())
        .expect("a pid");
    assert!(grandchild > 0 && running(grandchild));

    // The server is in the ledger under its own pid, and what it starts
    // inherits the marker, so a later daemon could find it after a crash.
    let (key, pid, marker) = ledger.live.lock().unwrap()[0].clone();
    assert_eq!(marker.len(), 32);
    let expected = format!("REIN_AGENT_LAUNCH={marker}");
    assert!(
        environment(pid).contains(&expected),
        "the server has the marker"
    );
    assert!(
        environment(grandchild).contains(&expected),
        "and so does what it started"
    );

    upstream.shutdown().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while running(grandchild) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !running(grandchild),
        "the grandchild was ended with the server"
    );
    assert!(!running(pid), "and so was the server");
    assert_eq!(
        *ledger.removed.lock().unwrap(),
        vec![key],
        "the ledger forgets it once it is gone"
    );
}
