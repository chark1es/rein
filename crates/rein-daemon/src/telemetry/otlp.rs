//! What is recorded, and its OTLP JSON encoding (OTLP 1.x over HTTP).
//!
//! The protobuf JSON mapping writes 64-bit integers as strings and trace and
//! span ids as lowercase hex.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tracing::{Level, Metadata};

/// An attribute's value. Text is `'static` on purpose: see the module docs of
/// [`crate::telemetry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Value {
    Text(&'static str),
    Int(i64),
}

pub(super) type Attribute = (&'static str, Value);

/// A trace id and the id of one span in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SpanIds {
    trace: u128,
    span: u64,
}

impl SpanIds {
    /// A new trace. Zero is not a valid id in OpenTelemetry.
    pub(super) fn random() -> Self {
        Self {
            trace: rand::random::<u128>().max(1),
            span: rand::random::<u64>().max(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpanKind {
    Internal = 1,
    Server = 2,
}

#[derive(Debug)]
pub(super) struct Span {
    pub(super) name: &'static str,
    pub(super) kind: SpanKind,
    pub(super) ids: SpanIds,
    pub(super) start: SystemTime,
    pub(super) end: SystemTime,
    pub(super) failed: bool,
    pub(super) attributes: Vec<Attribute>,
}

#[derive(Debug)]
pub(super) struct LogRecord {
    at: SystemTime,
    level: Level,
    body: &'static str,
    attributes: Vec<Attribute>,
    ids: Option<SpanIds>,
}

impl LogRecord {
    /// A record the daemon writes for telemetry itself.
    pub(super) fn operation(level: Level, body: &'static str) -> Self {
        Self {
            at: SystemTime::now(),
            level,
            body,
            attributes: Vec::new(),
            ids: None,
        }
    }

    /// A line of the daemon's log. It is built from the callsite alone, so the
    /// line's message and values cannot be part of it.
    pub(super) fn line(metadata: &'static Metadata<'static>) -> Self {
        let mut record = Self::operation(*metadata.level(), metadata.target());
        if let Some(line) = metadata.line() {
            record = record.with("code.line.number", Value::Int(i64::from(line)));
        }
        record
    }

    pub(super) fn with(mut self, name: &'static str, value: Value) -> Self {
        self.attributes.push((name, value));
        self
    }

    pub(super) fn within(mut self, ids: SpanIds) -> Self {
        self.ids = Some(ids);
        self
    }
}

/// Upper bounds of the request buckets, in seconds.
const REQUEST_BOUNDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Upper bounds of the turn buckets, in seconds.
const TURN_BOUNDS: &[f64] = &[
    1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
];

#[derive(Clone, Debug)]
struct Histogram {
    bounds: &'static [f64],
    buckets: Vec<u64>,
    count: u64,
    sum: f64,
}

impl Histogram {
    fn new(bounds: &'static [f64]) -> Self {
        Self {
            bounds,
            buckets: vec![0; bounds.len() + 1],
            count: 0,
            sum: 0.0,
        }
    }

    fn record(&mut self, took: Duration) {
        let seconds = took.as_secs_f64();
        // A bound belongs to the bucket it ends.
        let bucket = self.bounds.partition_point(|bound| *bound < seconds);
        self.buckets[bucket] += 1;
        self.count += 1;
        self.sum += seconds;
    }
}

/// Totals since the daemon started, keyed by two fixed words each. They grow
/// with the number of request kinds and harnesses, not with use.
#[derive(Clone, Debug, Default)]
pub(super) struct Metrics {
    requests: HashMap<(&'static str, &'static str), Histogram>,
    turns: HashMap<(&'static str, &'static str), Histogram>,
}

impl Metrics {
    pub(super) fn request(&mut self, method: &'static str, outcome: &'static str, took: Duration) {
        self.requests
            .entry((method, outcome))
            .or_insert_with(|| Histogram::new(REQUEST_BOUNDS))
            .record(took);
    }

    pub(super) fn turn(&mut self, harness: &'static str, outcome: &'static str, took: Duration) {
        self.turns
            .entry((harness, outcome))
            .or_insert_with(|| Histogram::new(TURN_BOUNDS))
            .record(took);
    }
}

/// The readings taken when metrics are sent, beside the totals.
#[derive(Clone, Copy, Debug)]
pub(super) struct Readings {
    pub(super) started: SystemTime,
    pub(super) now: SystemTime,
    pub(super) connections: u64,
    pub(super) dropped_spans: u64,
    pub(super) dropped_logs: u64,
}

/// Who is reporting: the program, its version and operating system, and an id
/// that is new on every start. Not the computer's name or the person's.
pub(super) fn resource() -> serde_json::Value {
    let text = |key: &str, value: &str| json!({"key": key, "value": {"stringValue": value}});
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    json!({"attributes": [
        text("service.name", "reind"),
        text("service.version", crate::version()),
        text("service.instance.id", &uuid::Uuid::now_v7().to_string()),
        text("os.type", os),
    ]})
}

pub(super) fn encode_spans(resource: &serde_json::Value, spans: &[Span]) -> Vec<u8> {
    let spans = spans
        .iter()
        .map(|span| {
            json!({
                "traceId": format!("{:032x}", span.ids.trace),
                "spanId": format!("{:016x}", span.ids.span),
                "name": span.name,
                "kind": span.kind as u8,
                "startTimeUnixNano": nanos(span.start),
                "endTimeUnixNano": nanos(span.end),
                "attributes": attributes(&span.attributes),
                "status": if span.failed { json!({"code": 2}) } else { json!({}) },
            })
        })
        .collect::<Vec<_>>();
    bytes(&json!({"resourceSpans": [{
        "resource": resource,
        "scopeSpans": [{"scope": scope(), "spans": spans}],
    }]}))
}

pub(super) fn encode_logs(resource: &serde_json::Value, records: &[LogRecord]) -> Vec<u8> {
    let records = records
        .iter()
        .map(|record| {
            let (number, text) = severity(record.level);
            let at = nanos(record.at);
            let mut encoded = json!({
                "timeUnixNano": at,
                "observedTimeUnixNano": at,
                "severityNumber": number,
                "severityText": text,
                "body": {"stringValue": record.body},
                "attributes": attributes(&record.attributes),
            });
            if let Some(ids) = record.ids {
                encoded["traceId"] = json!(format!("{:032x}", ids.trace));
                encoded["spanId"] = json!(format!("{:016x}", ids.span));
            }
            encoded
        })
        .collect::<Vec<_>>();
    bytes(&json!({"resourceLogs": [{
        "resource": resource,
        "scopeLogs": [{"scope": scope(), "logRecords": records}],
    }]}))
}

pub(super) fn encode_metrics(
    resource: &serde_json::Value,
    metrics: &Metrics,
    readings: &Readings,
) -> Vec<u8> {
    let start = nanos(readings.started);
    let now = nanos(readings.now);
    let dropped = |signal: &'static str, count: u64| {
        json!({
            "attributes": attributes(&[("rein.signal", Value::Text(signal))]),
            "startTimeUnixNano": start,
            "timeUnixNano": now,
            "asInt": count.to_string(),
        })
    };
    let mut encoded = Vec::with_capacity(5);
    // A metric with no points yet is left out.
    if !metrics.requests.is_empty() {
        encoded.push(encode_histogram(
            "rein.request.duration",
            "rein.request.method",
            &metrics.requests,
            readings,
        ));
    }
    if !metrics.turns.is_empty() {
        encoded.push(encode_histogram(
            "rein.agent.turn.duration",
            "rein.harness",
            &metrics.turns,
            readings,
        ));
    }
    let uptime = readings
        .now
        .duration_since(readings.started)
        .unwrap_or_default()
        .as_secs();
    encoded.push(json!({
        "name": "process.uptime",
        "unit": "s",
        "gauge": {"dataPoints": [{"timeUnixNano": now, "asInt": uptime.to_string()}]},
    }));
    encoded.push(json!({
        "name": "rein.connections",
        "unit": "{connection}",
        "gauge": {"dataPoints": [
            {"timeUnixNano": now, "asInt": readings.connections.to_string()},
        ]},
    }));
    encoded.push(json!({
        "name": "rein.telemetry.dropped",
        "unit": "{record}",
        "sum": {
            "aggregationTemporality": 2,
            "isMonotonic": true,
            "dataPoints": [
                dropped("traces", readings.dropped_spans),
                dropped("logs", readings.dropped_logs),
            ],
        },
    }));
    bytes(&json!({"resourceMetrics": [{
        "resource": resource,
        "scopeMetrics": [{"scope": scope(), "metrics": encoded}],
    }]}))
}

/// One duration metric; `key` names what the first word of each series is.
fn encode_histogram(
    name: &str,
    key: &'static str,
    series: &HashMap<(&'static str, &'static str), Histogram>,
    readings: &Readings,
) -> serde_json::Value {
    let points = series
        .iter()
        .map(|((what, outcome), histogram)| {
            let buckets = histogram.buckets.iter().map(u64::to_string);
            json!({
                "attributes": attributes(&[
                    (key, Value::Text(*what)),
                    ("rein.outcome", Value::Text(*outcome)),
                ]),
                "startTimeUnixNano": nanos(readings.started),
                "timeUnixNano": nanos(readings.now),
                "count": histogram.count.to_string(),
                "sum": histogram.sum,
                "bucketCounts": buckets.collect::<Vec<_>>(),
                "explicitBounds": histogram.bounds,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "name": name,
        "unit": "s",
        "histogram": {"aggregationTemporality": 2, "dataPoints": points},
    })
}

fn scope() -> serde_json::Value {
    json!({"name": "rein-daemon", "version": crate::version()})
}

fn attributes(attributes: &[Attribute]) -> Vec<serde_json::Value> {
    attributes
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Text(text) => json!({"stringValue": text}),
                Value::Int(number) => json!({"intValue": number.to_string()}),
            };
            json!({"key": key, "value": value})
        })
        .collect()
}

fn severity(level: Level) -> (u8, &'static str) {
    match level {
        Level::ERROR => (17, "ERROR"),
        Level::WARN => (13, "WARN"),
        Level::INFO => (9, "INFO"),
        Level::DEBUG => (5, "DEBUG"),
        Level::TRACE => (1, "TRACE"),
    }
}

fn nanos(at: SystemTime) -> String {
    at.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    value.to_string().into_bytes()
}
