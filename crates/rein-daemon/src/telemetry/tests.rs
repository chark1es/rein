use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use reqwest::header::HeaderMap;
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::export::{Dropped, Exporter, QUEUE_CAPACITY, Recorder, prepare, run_batches};
use super::otlp::{
    LogRecord, Metrics, Readings, Span, SpanIds, SpanKind, Value, encode_logs, encode_metrics,
    encode_spans, resource,
};
use super::{
    ClientRequest, HarnessKind, ProtoError, ProtoErrorCode, RequestTimer, TurnStatus, claim,
    config, exports_line, request_method, turn_finished,
};

fn settings(file: Json) -> Result<Option<config::Settings>, String> {
    config::parse(file.to_string().as_bytes())
}

fn refusal(file: Json) -> String {
    settings(file).err().expect("the file is refused")
}

fn span(name: &'static str) -> Span {
    Span {
        name,
        kind: SpanKind::Server,
        ids: SpanIds::random(),
        start: UNIX_EPOCH + Duration::from_nanos(1_700_000_000_000_000_001),
        end: UNIX_EPOCH + Duration::from_nanos(1_700_000_000_500_000_001),
        failed: true,
        attributes: vec![("rein.outcome", Value::Text("internal"))],
    }
}

fn decoded(payload: Vec<u8>) -> Json {
    serde_json::from_slice(&payload).expect("valid JSON")
}

#[test]
fn telemetry_is_off_without_a_file_or_an_address() {
    let dir = tempfile::tempdir().unwrap();
    assert!(config::load(dir.path()).unwrap().is_none());
    assert!(settings(json!({})).unwrap().is_none());
    assert!(settings(json!({"endpoint": "  "})).unwrap().is_none());
    assert!(
        settings(json!({"headers": {"authorization": "x"}}))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_base_address_names_every_signal_and_an_own_address_wins() {
    let all = settings(json!({
        "endpoint": "https://collector.test/otlp/",
        "logs_endpoint": "https://logs.test/ingest?team=1",
    }))
    .unwrap()
    .unwrap();
    assert_eq!(
        all.traces.unwrap().as_str(),
        "https://collector.test/otlp/v1/traces"
    );
    assert_eq!(
        all.metrics.unwrap().as_str(),
        "https://collector.test/otlp/v1/metrics"
    );
    assert_eq!(
        all.logs.unwrap().as_str(),
        "https://logs.test/ingest?team=1"
    );

    let one = settings(json!({"metrics_endpoint": "http://10.0.0.4:4318/v1/metrics"}))
        .unwrap()
        .unwrap();
    assert!(one.metrics.is_some());
    assert!(one.traces.is_none() && one.logs.is_none());
}

#[test]
fn unsafe_or_mistyped_settings_are_refused_without_quoting_them() {
    for file in [
        json!({"endpoint": "ftp://hunter2.test"}),
        json!({"endpoint": "https://me:hunter2@collector.test"}),
        json!({"endpoint": "https://collector.test/?key=hunter2"}),
        json!({"endpoint": "https://collector.test/#hunter2"}),
        json!({"endpoint": "http://collector.test", "headers": {"x-key": "hunter2"}}),
        json!({"endpoint": "https://collector.test", "headers": "hunter2"}),
        json!({"endpoint": "https://collector.test", "headers": {"x-key": "hunter2\n"}}),
        json!({"endpont": "https://collector.test/hunter2"}),
    ] {
        let reason = refusal(file.clone());
        assert!(!reason.contains("hunter2"), "{file} gave {reason}");
    }
    // This computer is not a network.
    for local in [
        "http://localhost:4318",
        "http://127.0.0.1:4318",
        "http://[::1]:4318",
    ] {
        assert!(
            settings(json!({"endpoint": local, "headers": {"x-key": "k"}}))
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn headers_that_would_break_the_request_are_refused() {
    for name in [
        "Content-Type",
        "content-length",
        "HOST",
        "Transfer-Encoding",
        "content-encoding",
        "connection",
        "expect",
    ] {
        let reason = refusal(json!({
            "endpoint": "https://collector.test",
            "headers": {"x-key": "k", name: "hunter2"},
        }));
        assert!(reason.contains(&name.to_ascii_lowercase()), "{reason}");
        assert!(!reason.contains("hunter2"), "{reason}");
    }
    let kept = settings(json!({
        "endpoint": "https://collector.test",
        "headers": {"Authorization": "Bearer k", "x-content-type": "k"},
    }))
    .unwrap()
    .unwrap();
    assert_eq!(kept.headers.len(), 2);
}

#[test]
fn a_request_is_named_by_its_kind_and_never_its_contents() {
    let upload = ClientRequest::AbortUpload {
        upload_id: "/home/someone/secret".into(),
    };
    assert_eq!(request_method(&upload), "abort_upload");
    assert_eq!(request_method(&ClientRequest::ListHosts), "list_hosts");
    let once = ClientRequest::Once {
        action_id: "action".into(),
        request: Box::new(upload),
    };
    let name = request_method(&once);
    assert_eq!(name, "abort_upload");
    // The same kind is the same word, not another copy of it.
    assert!(std::ptr::eq(name, request_method(&once)));
}

#[test]
fn a_log_line_is_exported_without_its_message_or_values() {
    #[derive(Clone, Default)]
    struct Collect(Arc<Mutex<Vec<LogRecord>>>);

    impl<S: tracing::Subscriber> Layer<S> for Collect {
        fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
            if exports_line(event.metadata()) {
                self.0
                    .lock()
                    .unwrap()
                    .push(LogRecord::line(event.metadata()));
            }
        }
    }

    let lines = Collect::default();
    let subscriber = tracing_subscriber::registry().with(lines.clone());
    tracing::subscriber::with_default(subscriber, || {
        let path = "/home/someone/project";
        tracing::warn!(target: "rein_daemon::sample", path, token = "hunter2", "opened {path}");
        tracing::debug!(target: "rein_daemon::sample", "too detailed");
        tracing::warn!(target: "hyper::client", "not rein's");
        tracing::warn!(target: "rein_daemon::telemetry::export", "about the exporter itself");
    });
    let lines = lines.0.lock().unwrap();
    assert_eq!(lines.len(), 1);
    let encoded = decoded(encode_logs(&json!({}), &lines));
    let record = &encoded["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(record["severityNumber"], 13);
    assert_eq!(record["severityText"], "WARN");
    assert_eq!(record["body"]["stringValue"], "rein_daemon::sample");
    assert_eq!(record["attributes"][0]["key"], "code.line.number");
    let text = encoded.to_string();
    for private in ["someone", "hunter2", "opened", "token"] {
        assert!(!text.contains(private), "{private} left the computer");
    }
}

#[test]
fn spans_use_the_otlp_json_encoding() {
    let encoded = decoded(encode_spans(&resource(), &[span("get_thread")]));
    let group = &encoded["resourceSpans"][0];
    let named = group["resource"]["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|attribute| attribute["key"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            "service.name",
            "service.version",
            "service.instance.id",
            "os.type"
        ]
    );
    let span = &group["scopeSpans"][0]["spans"][0];
    assert_eq!(span["name"], "get_thread");
    assert_eq!(span["kind"], 2);
    assert_eq!(span["startTimeUnixNano"], "1700000000000000001");
    assert_eq!(span["endTimeUnixNano"], "1700000000500000001");
    assert_eq!(span["status"]["code"], 2);
    for (id, length) in [("traceId", 32), ("spanId", 16)] {
        let id = span[id].as_str().unwrap();
        assert_eq!(id.len(), length);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}

#[test]
fn durations_fall_in_the_bucket_whose_bound_they_do_not_pass() {
    let mut metrics = Metrics::default();
    metrics.request("get_thread", "ok", Duration::from_millis(5));
    metrics.request("get_thread", "ok", Duration::from_millis(6));
    metrics.request("get_thread", "ok", Duration::from_secs(60));
    let encoded = decoded(encode_metrics(
        &json!({}),
        &metrics,
        &Readings {
            started: UNIX_EPOCH,
            now: UNIX_EPOCH + Duration::from_secs(90),
            connections: 2,
            dropped_spans: 3,
            dropped_logs: 0,
        },
    ));
    let sent = encoded["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .unwrap();
    let metric = |name: &str| {
        sent.iter()
            .find(|metric| metric["name"] == name)
            .unwrap_or_else(|| panic!("{name} is sent"))
    };
    let point = &metric("rein.request.duration")["histogram"]["dataPoints"][0];
    assert_eq!(point["count"], "3");
    let buckets = point["bucketCounts"].as_array().unwrap();
    assert_eq!(
        buckets.len(),
        point["explicitBounds"].as_array().unwrap().len() + 1
    );
    assert_eq!(buckets[0], "1");
    assert_eq!(buckets[1], "1");
    assert_eq!(buckets.last().unwrap(), "1");
    assert_eq!(
        metric("process.uptime")["gauge"]["dataPoints"][0]["asInt"],
        "90"
    );
    assert_eq!(
        metric("rein.connections")["gauge"]["dataPoints"][0]["asInt"],
        "2"
    );
    assert_eq!(
        metric("rein.telemetry.dropped")["sum"]["dataPoints"][0]["asInt"],
        "3"
    );
    // No turn has run, so there is nothing to say about turns.
    assert!(
        sent.iter()
            .all(|metric| metric["name"] != "rein.agent.turn.duration")
    );
}

#[test]
fn a_full_queue_drops_and_counts_instead_of_waiting() {
    let (queue, _records) = mpsc::channel(1);
    let recorder = Recorder {
        spans: Some(queue),
        logs: None,
        metrics: None,
        dropped: Arc::new(Dropped::default()),
    };
    for _ in 0..3 {
        recorder.span(span("get_thread"));
    }
    // A signal nobody asked for is not a loss.
    recorder.log(LogRecord::operation(tracing::Level::INFO, "daemon started"));
    assert_eq!(recorder.dropped.spans.load(Ordering::Relaxed), 2);
    assert_eq!(recorder.dropped.logs.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_stop_sends_what_is_queued_with_the_configured_headers() {
    let collector = MockServer::start().await;
    for signal in ["traces", "metrics", "logs"] {
        Mock::given(method("POST"))
            .and(path(format!("/v1/{signal}")))
            .and(header("content-type", "application/json"))
            .and(header("x-key", "k"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&collector)
            .await;
    }
    let settings = settings(json!({
        "endpoint": collector.uri(),
        "headers": {"x-key": "k"},
    }))
    .unwrap()
    .unwrap();
    let (recorder, exports) = prepare(settings).unwrap();
    let session = exports.start();
    recorder.span(span("get_thread"));
    recorder.span(span("list_threads"));
    recorder.log(LogRecord::operation(tracing::Level::INFO, "daemon started"));
    recorder.request("get_thread", "ok", Duration::from_millis(1));
    session.finish(Duration::from_secs(10)).await;

    let requests = collector.received_requests().await.unwrap();
    let traces = requests
        .iter()
        .find(|request| request.url.path() == "/v1/traces")
        .unwrap();
    let body: Json = serde_json::from_slice(&traces.body).unwrap();
    assert_eq!(
        body["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn a_stop_that_runs_out_of_time_leaves_no_task_behind() {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
        .mount(&collector)
        .await;
    let settings = settings(json!({"endpoint": collector.uri()}))
        .unwrap()
        .unwrap();
    let (recorder, exports) = prepare(settings).unwrap();
    let session = exports.start();
    recorder.span(span("get_thread"));
    recorder.log(LogRecord::operation(tracing::Level::INFO, "daemon started"));
    session.finish(Duration::from_millis(200)).await;
    // Each task owns the other end of its queue, or a share of the totals.
    assert!(recorder.spans.unwrap().is_closed());
    assert!(recorder.logs.unwrap().is_closed());
    assert_eq!(Arc::strong_count(&recorder.metrics.unwrap()), 1);
}

#[tokio::test]
async fn only_one_of_many_starts_ever_sends() {
    const STARTS: usize = 8;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&collector)
        .await;
    let slot = Arc::new(OnceLock::<Recorder>::new());
    let together = Arc::new(Barrier::new(STARTS));
    let starts = (0..STARTS)
        .map(|_| {
            let (slot, together) = (Arc::clone(&slot), Arc::clone(&together));
            let settings = settings(json!({"metrics_endpoint": collector.uri()}))
                .unwrap()
                .unwrap();
            tokio::task::spawn_blocking(move || {
                together.wait();
                claim(&slot, settings).unwrap()
            })
        })
        .collect::<Vec<_>>();
    let mut sessions = Vec::new();
    for start in starts {
        sessions.extend(start.await.unwrap());
    }
    assert_eq!(sessions.len(), 1);

    // The one that won still sends its last totals.
    slot.get()
        .unwrap()
        .request("get_thread", "ok", Duration::from_millis(1));
    sessions
        .pop()
        .unwrap()
        .finish(Duration::from_secs(10))
        .await;
    let requests = collector.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(String::from_utf8_lossy(&requests[0].body).contains("get_thread"));
}

/// An exporter for `collector`, and the switch that stops it.
fn exporter(collector: &MockServer) -> (Exporter, watch::Sender<bool>) {
    let (stop, stopping) = watch::channel(false);
    let exporter = Exporter {
        signal: "traces",
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        url: format!("{}/v1/traces", collector.uri()).parse().unwrap(),
        headers: HeaderMap::new(),
        stopping,
        failing: false,
    };
    (exporter, stop)
}

#[tokio::test]
async fn a_busy_collector_is_tried_again_and_a_refusal_is_not() {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&collector)
        .await;
    let accepted = Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount_as_scoped(&collector)
        .await;
    let (mut exporter, _stop) = exporter(&collector);
    assert!(exporter.send(b"{}".to_vec()).await);
    drop(accepted);

    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&collector)
        .await;
    assert!(!exporter.send(b"{}".to_vec()).await);
    assert!(exporter.failing);
}

#[tokio::test]
async fn a_stop_during_the_wait_for_a_retry_sends_nothing_more() {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "30"))
        .expect(1)
        .mount(&collector)
        .await;
    let (mut exporter, stop) = exporter(&collector);
    let sending = tokio::spawn(async move { exporter.send(b"{}".to_vec()).await });
    while collector.received_requests().await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Long enough for the answer to arrive and the wait to begin.
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.send_replace(true);
    let taken = tokio::time::timeout(Duration::from_secs(5), sending)
        .await
        .expect("the stop ends the wait")
        .unwrap();
    assert!(!taken);
}

#[tokio::test]
async fn a_batch_the_collector_refuses_is_counted_as_lost() {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&collector)
        .await;
    let (exporter, stop) = exporter(&collector);
    let (queue, records) = mpsc::channel(QUEUE_CAPACITY);
    for _ in 0..5 {
        queue.try_send(span("get_thread")).unwrap();
    }
    stop.send_replace(true);
    let lost = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&lost);
    run_batches(
        exporter,
        records,
        |batch: &[Span]| encode_spans(&json!({}), batch),
        move |count| {
            counted.fetch_add(count, Ordering::Relaxed);
        },
    )
    .await;
    assert_eq!(lost.load(Ordering::Relaxed), 5);
}

#[test]
fn a_refused_request_keeps_only_the_class_of_its_error() {
    let mut timer = RequestTimer::noting();
    assert_eq!(timer.noted(), ("invalid", None));
    timer.name(&ClientRequest::ListHosts);
    timer.refused(&ProtoError::plain(
        ProtoErrorCode::NotFound,
        "/home/someone/secret is gone",
    ));
    assert_eq!(timer.noted(), ("list_hosts", Some("not_found")));
}

#[test]
fn nothing_is_timed_while_telemetry_is_off() {
    let mut timer = RequestTimer::start();
    timer.name(&ClientRequest::ListHosts);
    timer.outcome(&Ok::<_, ProtoError>(()));
    assert!(timer.started.is_none());
    assert_eq!(timer.method, "invalid");
    assert!(timer.outcome.is_none());
    timer.finish(true);
    turn_finished(HarnessKind::Codex, TurnStatus::Failed, Duration::ZERO);
}
