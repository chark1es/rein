//! Bytes on the wire for opening a long thread (ADR-211).
//!
//! Builds one thread page the way the daemon sends it (256 KiB of
//! transcript events, split into 192 KiB wire chunks), runs it through the
//! real session layer (fragments, 256-byte padding buckets, Noise tag and
//! packet header), and counts the bytes a direct socket and a relay socket
//! carry before and after: JSON + base64 relay frames and no compression,
//! against binary relay frames and deflate inside the channel.
//!
//! `cargo test -p rein-transport --test wire_size -- --ignored --nocapture`
//! prints the table the PR quotes; the plain test keeps the saving honest.
//!
//! The byte counts come from a synthetic corpus (docs prose, source and test
//! output cycled into transcript events), not a recorded thread. The deflate
//! and inflate times are measured; the time to first render built from them
//! is a transfer model, not a measurement over a real relay.

// The compressor is part of the native build only.
#![cfg(feature = "native")]

use std::time::Instant;

use rein_protocol::RelayFrame;
use rein_transport::compress::deflate_frame;
use rein_transport::session::{Incoming, IncomingKind};
use rein_transport::wire::{PACKET_HEADER_LEN, Record};
use rein_transport::{AppFrame, SessionLayer};

/// Noise ChaChaPoly authentication tag.
const NOISE_TAG: usize = 16;
/// The daemon's thread page budget and wire chunk size.
const PAGE_BYTES: usize = 256 * 1024;
const CHUNK_BYTES: usize = 192 * 1024;
/// A browser relay `conn_id` is 16 random bytes in hex.
const CONN_ID: &str = "0123456789abcdef0123456789abcdef";

/// Text that reads like a coding agent's transcript: prose from the docs,
/// code from the sources, test output.
fn corpus() -> (&'static str, &'static str) {
    (
        include_str!("../../../docs/transport.md"),
        include_str!("../src/engine.rs"),
    )
}

/// One thread page: `{"kind":"response",...,"events":[...]}` with about
/// `PAGE_BYTES` of events, shaped like the journal's.
fn thread_page() -> String {
    let (prose, code) = corpus();
    let prose: Vec<&str> = prose.split("\n\n").filter(|p| p.len() > 40).collect();
    let code: Vec<&str> = code.split("\n\n").filter(|p| p.len() > 40).collect();
    let thread = "thr_01JF3Z8K9QW2M4N6P8R0T2V4X6";
    let mut events = Vec::new();
    let mut size = 0;
    let mut seq = 48_211u64;
    let mut turn = 0usize;
    while size < PAGE_BYTES {
        let turn_id = format!("turn_01JF3Z{turn:014}");
        let mut push = |event: serde_json::Value| {
            seq += 1;
            let event = serde_json::json!({ "seq": seq, "event": event });
            size += event.to_string().len();
            events.push(event);
        };
        push(
            serde_json::json!({"type": "turn_started", "thread_id": thread, "turn_id": turn_id,
            "started_at": "2026-12-20T18:04:11.381Z", "harness": "claude"}),
        );
        push(
            serde_json::json!({"type": "item_completed", "thread_id": thread, "turn_id": turn_id,
            "item": {"type": "user_message", "id": format!("msg_{turn}_user"), "text": prose[turn % prose.len()]
                .chars().take(240).collect::<String>()}}),
        );
        for step in 0..4 {
            let index = turn * 4 + step;
            push(
                serde_json::json!({"type": "tool_call", "thread_id": thread, "turn_id": turn_id,
                "tool_call": {"id": format!("toolu_01{index:020}"), "name": "Read", "status": "completed",
                    "input": {"file_path": "/home/dev/rein/crates/rein-transport/src/engine.rs",
                        "offset": index * 40, "limit": 40},
                    "output": code[index % code.len()]}}),
            );
        }
        push(
            serde_json::json!({"type": "tool_call", "thread_id": thread, "turn_id": turn_id,
            "tool_call": {"id": format!("toolu_02{turn:020}"), "name": "Bash", "status": "completed",
                "input": {"command": "cargo test -p rein-transport"},
                "output": format!("running 42 tests\n{}test result: ok. 42 passed; 0 failed",
                    (0..42).map(|n| format!("test session::tests::case_{n} ... ok\n")).collect::<String>())}}),
        );
        push(
            serde_json::json!({"type": "item_completed", "thread_id": thread, "turn_id": turn_id,
            "item": {"type": "agent_message", "id": format!("msg_{turn}_agent"),
                "text": format!("{}\n\n{}", prose[(turn * 3 + 1) % prose.len()], prose[(turn * 3 + 2) % prose.len()])}}),
        );
        push(
            serde_json::json!({"type": "turn_completed", "thread_id": thread, "turn_id": turn_id,
            "status": "completed", "usage": {"input_tokens": 18_204 + turn, "output_tokens": 1_377,
                "cache_read_tokens": 160_022, "cost_usd": 0.0412}}),
        );
        turn += 1;
    }
    serde_json::json!({"kind": "response", "id": 41, "result": {"ok": {"type": "thread",
        "summary": {"thread_id": thread, "title": "Make the relay path cheaper"},
        "events": events, "next_seq": seq, "more": true}}})
    .to_string()
}

/// The daemon's wire chunking (`chunked_frames` in rein-daemon's server).
fn wire_frames(text: &str) -> Vec<String> {
    if text.len() <= CHUNK_BYTES {
        return vec![text.to_owned()];
    }
    let mut frames = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while start < text.len() {
        let mut end = (start + CHUNK_BYTES).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        frames.push(
            serde_json::json!({"kind": "chunk", "index": index, "last": end == text.len(),
                "data": &text[start..end]})
            .to_string(),
        );
        start = end;
        index += 1;
    }
    frames
}

#[derive(Debug, Default)]
struct Wire {
    /// Application bytes before the session layer.
    app: usize,
    /// Noise packets (what a direct socket carries).
    packets: usize,
    direct: usize,
    relay_json: usize,
    relay_binary: usize,
}

/// Runs `frames` through a real session layer and counts what each path
/// carries. Returns the counts and the frames as the receiver delivered them.
fn carry(frames: Vec<AppFrame>) -> (Wire, Vec<AppFrame>) {
    let mut sender = SessionLayer::new();
    let mut receiver = SessionLayer::new();
    let mut wire = Wire::default();
    for frame in frames {
        wire.app += frame.payload.len();
        sender.enqueue(frame, 0).expect("fits the window");
    }
    for out in sender.sendable(0, 1_000, false) {
        let mut record = Record::data(out.binary, out.payload.to_vec());
        record.compressed = out.compressed;
        record.seq = out.seq;
        record.msg_id = out.msg_id;
        record.frag_index = out.frag_index;
        record.frag_last = out.frag_last;
        let sealed = record.encode_plaintext().expect("record").len() + NOISE_TAG;
        let packet = vec![0u8; PACKET_HEADER_LEN + sealed];
        wire.packets += 1;
        wire.direct += packet.len();
        let json = serde_json::to_string(&rein_protocol::RelayServerEvent::Frame {
            frame: RelayFrame::data(CONN_ID, packet.clone()),
        })
        .expect("json");
        wire.relay_json += json.len();
        wire.relay_binary += RelayFrame::data(CONN_ID, packet)
            .encode_binary()
            .expect("data")
            .len();
        receiver
            .on_record(
                Incoming {
                    kind: IncomingKind::Data,
                    binary: out.binary,
                    compressed: out.compressed,
                    msg_id: out.msg_id,
                    frag_index: out.frag_index,
                    frag_last: out.frag_last,
                    seq: out.seq,
                    ack: 0,
                    ack_bits: 0,
                    payload: out.payload.to_vec(),
                },
                0,
            )
            .expect("delivered");
    }
    (wire, receiver.take_deliveries())
}

struct Measured {
    page: usize,
    before: Wire,
    after: Wire,
    deflate_ms: f64,
    inflate_ms: f64,
}

fn measure() -> Measured {
    let page = thread_page();
    let frames = wire_frames(&page);
    let plain: Vec<AppFrame> = frames.iter().cloned().map(AppFrame::text).collect();
    let (before, delivered) = carry(plain.clone());
    assert_eq!(delivered, plain);

    let started = Instant::now();
    let packed: Vec<AppFrame> = plain.iter().cloned().map(deflate_frame).collect();
    let deflate_ms = started.elapsed().as_secs_f64() * 1e3;
    assert!(packed.iter().all(|frame| frame.compressed));
    let started = Instant::now();
    let (after, delivered) = carry(packed);
    let inflate_ms = started.elapsed().as_secs_f64() * 1e3;
    assert_eq!(delivered, plain, "the client gets the page it always got");
    Measured {
        page: page.len(),
        before,
        after,
        deflate_ms,
        inflate_ms,
    }
}

#[test]
fn a_long_thread_page_costs_the_relay_a_fraction_of_its_old_bytes() {
    let measured = measure();
    let Measured { before, after, .. } = &measured;
    assert!(
        after.relay_binary * 3 < before.relay_json,
        "relay: {} bytes now, {} before",
        after.relay_binary,
        before.relay_json
    );
    assert!(after.direct * 2 < before.direct);
}

/// Prints the numbers the PR quotes. Times are on this machine, release or
/// not as built; the link model is 5 Mbit/s and 150 ms round trip
/// (cellular) and 20 Mbit/s and 40 ms (a decent relay path).
#[test]
#[ignore = "prints a measurement"]
fn print_the_wire_size_table() {
    let Measured {
        page,
        before,
        after,
        deflate_ms,
        inflate_ms,
    } = measure();
    println!("thread page: {page} bytes of JSON");
    println!("                      before      after");
    println!("app frames      {:>10} {:>10}", before.app, after.app);
    println!(
        "noise packets   {:>10} {:>10}",
        before.packets, after.packets
    );
    println!("direct bytes    {:>10} {:>10}", before.direct, after.direct);
    println!(
        "relay bytes     {:>10} {:>10}",
        before.relay_json, after.relay_binary
    );
    println!("deflate {deflate_ms:.2} ms (daemon), inflate {inflate_ms:.2} ms (client, native)");
    for (name, mbit, rtt_ms) in [
        ("cellular 5 Mbit/s 150 ms", 5.0, 150.0),
        ("relay 20 Mbit/s 40 ms", 20.0, 40.0),
    ] {
        let transfer = |bytes: usize| bytes as f64 * 8.0 / (mbit * 1e6) * 1e3;
        let old = rtt_ms + transfer(before.relay_json);
        let new = rtt_ms + transfer(after.relay_binary) + deflate_ms + inflate_ms;
        println!(
            "{name}: first page on screen after ~{old:.0} ms before, ~{new:.0} ms after (transfer model)"
        );
    }
}
