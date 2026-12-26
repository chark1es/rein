//! Bounded queues and the tasks that post them.
//!
//! Each signal has its own task, so a refused traces address never holds back
//! logs or metrics.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use futures::future::BoxFuture;
use reqwest::header::{CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use url::Url;

use super::config::Settings;
use super::otlp::{self, LogRecord, Metrics, Readings, Span};

/// How many spans, and how many log records, may wait. The next one is
/// dropped and counted.
pub(super) const QUEUE_CAPACITY: usize = 2048;

/// The most records in one request.
const BATCH: usize = 256;

/// How long a first record waits for others to share its request.
const BATCH_WINDOW: Duration = Duration::from_secs(5);

/// How often metrics are sent.
const METRICS_INTERVAL: Duration = Duration::from_secs(60);

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How often one batch is tried before it is dropped.
const ATTEMPTS: u32 = 3;

/// The wait before the first retry; each later one waits that much longer.
const RETRY_WAIT: Duration = Duration::from_secs(2);

/// The longest wait a collector's `Retry-After` is given.
const RETRY_WAIT_MAX: Duration = Duration::from_secs(30);

/// Spans and log records that never reached the collector.
#[derive(Default)]
pub(super) struct Dropped {
    pub(super) spans: AtomicU64,
    pub(super) logs: AtomicU64,
}

/// Takes records from the daemon without ever waiting.
pub(super) struct Recorder {
    pub(super) spans: Option<mpsc::Sender<Span>>,
    pub(super) logs: Option<mpsc::Sender<LogRecord>>,
    pub(super) metrics: Option<Arc<Mutex<Metrics>>>,
    pub(super) dropped: Arc<Dropped>,
}

impl Recorder {
    pub(super) fn exports_logs(&self) -> bool {
        self.logs.is_some()
    }

    pub(super) fn span(&self, span: Span) {
        if let Some(queue) = &self.spans
            && queue.try_send(span).is_err()
        {
            self.dropped.spans.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn log(&self, record: LogRecord) {
        if let Some(queue) = &self.logs
            && queue.try_send(record).is_err()
        {
            self.dropped.logs.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn request(&self, method: &'static str, outcome: &'static str, took: Duration) {
        if let Some(metrics) = &self.metrics {
            lock(metrics).request(method, outcome, took);
        }
    }

    pub(super) fn turn(&self, harness: &'static str, outcome: &'static str, took: Duration) {
        if let Some(metrics) = &self.metrics {
            lock(metrics).turn(harness, outcome, took);
        }
    }
}

fn lock(metrics: &Mutex<Metrics>) -> std::sync::MutexGuard<'_, Metrics> {
    metrics.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Export tasks that have not started: nothing runs, and nothing is sent,
/// until [`Self::start`]. Dropping them is silent.
pub(super) struct Exports {
    stop: watch::Sender<bool>,
    tasks: Vec<BoxFuture<'static, ()>>,
}

impl Exports {
    pub(super) fn start(self) -> Session {
        let mut tasks = JoinSet::new();
        for task in self.tasks {
            tasks.spawn(task);
        }
        Session {
            stop: self.stop,
            tasks,
        }
    }
}

/// The running export tasks. Dropping it aborts them.
pub(super) struct Session {
    stop: watch::Sender<bool>,
    tasks: JoinSet<()>,
}

impl Session {
    /// Sends what is queued, giving up after `wait`. No task outlives this:
    /// one still sending by then is aborted.
    pub(super) async fn finish(mut self, wait: Duration) {
        self.stop.send_replace(true);
        let flushed = async { while self.tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(wait, flushed).await.is_err() {
            self.tasks.shutdown().await;
        }
    }
}

/// Builds the recorder and one task per configured signal, none of them
/// started.
pub(super) fn prepare(settings: Settings) -> reqwest::Result<(Recorder, Exports)> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        // A redirect would hand the headers to an address nobody configured.
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let (stop, stopping) = watch::channel(false);
    let resource = Arc::new(otlp::resource());
    let dropped = Arc::new(Dropped::default());
    let exporter = |signal, url| Exporter {
        signal,
        client: client.clone(),
        url,
        headers: settings.headers.clone(),
        stopping: stopping.clone(),
        failing: false,
    };
    let mut tasks: Vec<BoxFuture<'static, ()>> = Vec::new();

    let spans = settings.traces.map(|url| {
        let (queue, records) = mpsc::channel(QUEUE_CAPACITY);
        let (resource, dropped) = (Arc::clone(&resource), Arc::clone(&dropped));
        tasks.push(Box::pin(run_batches(
            exporter("traces", url),
            records,
            move |batch: &[Span]| otlp::encode_spans(&resource, batch),
            move |lost| {
                dropped.spans.fetch_add(lost, Ordering::Relaxed);
            },
        )));
        queue
    });
    let logs = settings.logs.map(|url| {
        let (queue, records) = mpsc::channel(QUEUE_CAPACITY);
        let (resource, dropped) = (Arc::clone(&resource), Arc::clone(&dropped));
        tasks.push(Box::pin(run_batches(
            exporter("logs", url),
            records,
            move |batch: &[LogRecord]| otlp::encode_logs(&resource, batch),
            move |lost| {
                dropped.logs.fetch_add(lost, Ordering::Relaxed);
            },
        )));
        queue
    });
    let metrics = settings.metrics.map(|url| {
        let metrics = Arc::new(Mutex::new(Metrics::default()));
        tasks.push(Box::pin(run_metrics(
            exporter("metrics", url),
            Arc::clone(&metrics),
            Arc::clone(&dropped),
            Arc::clone(&resource),
        )));
        metrics
    });
    Ok((
        Recorder {
            spans,
            logs,
            metrics,
            dropped,
        },
        Exports { stop, tasks },
    ))
}

/// Posts one signal's payloads to its address.
pub(super) struct Exporter {
    pub(super) signal: &'static str,
    pub(super) client: reqwest::Client,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) stopping: watch::Receiver<bool>,
    /// Whether the last payload was lost, so an outage is logged once.
    pub(super) failing: bool,
}

/// Why a payload was not taken. Never the address or the collector's answer.
struct Refusal {
    reason: &'static str,
    status: Option<u16>,
    retry: bool,
    after: Option<Duration>,
}

impl Exporter {
    /// Delivers `payload`, trying again when that can help. Returns whether
    /// the collector took it.
    pub(super) async fn send(&mut self, payload: Vec<u8>) -> bool {
        let payload = Bytes::from(payload);
        let mut attempt = 1;
        loop {
            let refusal = match self.post(payload.clone()).await {
                Ok(()) => {
                    if self.failing {
                        self.failing = false;
                        tracing::info!(signal = self.signal, "telemetry export works again");
                    }
                    return true;
                }
                Err(refusal) => refusal,
            };
            let wait = refusal
                .after
                .unwrap_or(RETRY_WAIT * attempt)
                .min(RETRY_WAIT_MAX);
            if refusal.retry && attempt < ATTEMPTS && self.back_off(wait).await {
                attempt += 1;
                continue;
            }
            if !self.failing {
                self.failing = true;
                tracing::warn!(
                    signal = self.signal,
                    reason = refusal.reason,
                    status = refusal.status,
                    "telemetry export failed; records are dropped until it works again"
                );
            }
            return false;
        }
    }

    /// Waits before a retry. False, at once, when the daemon is stopping: what
    /// is left of the stop goes to records that were never tried.
    async fn back_off(&mut self, wait: Duration) -> bool {
        tokio::select! {
            // A stop that lands with the end of the wait still wins.
            biased;
            () = stopped(&mut self.stopping) => false,
            () = tokio::time::sleep(wait) => true,
        }
    }

    async fn post(&self, payload: Bytes) -> Result<(), Refusal> {
        let response = self
            .client
            .post(self.url.clone())
            .header(CONTENT_TYPE, "application/json")
            .headers(self.headers.clone())
            .body(payload)
            .send()
            .await
            .map_err(|error| Refusal {
                reason: if error.is_timeout() {
                    "timed out"
                } else if error.is_connect() {
                    "could not connect"
                } else {
                    "the request failed"
                },
                status: None,
                retry: true,
                after: None,
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        Err(Refusal {
            reason: "the collector refused it",
            status: Some(status.as_u16()),
            // The statuses OTLP calls retryable.
            retry: matches!(status.as_u16(), 429 | 502 | 503 | 504),
            after: response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse().ok())
                .map(Duration::from_secs),
        })
    }
}

/// Resolves once the daemon is stopping (or the session is gone).
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    drop(stopping.wait_for(|stop| *stop).await);
}

/// Sends queued records in batches until stopped, then what is left.
pub(super) async fn run_batches<T, E, L>(
    mut exporter: Exporter,
    mut records: mpsc::Receiver<T>,
    encode: E,
    lost: L,
) where
    T: Send + 'static,
    E: Fn(&[T]) -> Vec<u8> + Send + 'static,
    L: Fn(u64) + Send + 'static,
{
    let mut stopping = exporter.stopping.clone();
    let mut batch = Vec::new();
    loop {
        let mut last = tokio::select! {
            record = records.recv() => match record {
                Some(record) => {
                    batch.push(record);
                    false
                }
                None => true,
            },
            () = stopped(&mut stopping) => true,
        };
        if !last {
            let window = tokio::time::sleep(BATCH_WINDOW);
            tokio::pin!(window);
            while batch.len() < BATCH {
                tokio::select! {
                    record = records.recv() => match record {
                        Some(record) => batch.push(record),
                        None => {
                            last = true;
                            break;
                        }
                    },
                    () = &mut window => break,
                    () = stopped(&mut stopping) => {
                        last = true;
                        break;
                    }
                }
            }
        }
        loop {
            while last
                && batch.len() < BATCH
                && let Ok(record) = records.try_recv()
            {
                batch.push(record);
            }
            if batch.is_empty() {
                break;
            }
            let count = batch.len() as u64;
            let payload = encode(&batch);
            batch.clear();
            if !exporter.send(payload).await {
                lost(count);
            }
            if !last {
                break;
            }
        }
        if last {
            return;
        }
    }
}

/// Sends the totals every [`METRICS_INTERVAL`] and once more when stopped.
/// They are cumulative, so a lost payload is made up for by the next.
async fn run_metrics(
    mut exporter: Exporter,
    metrics: Arc<Mutex<Metrics>>,
    dropped: Arc<Dropped>,
    resource: Arc<serde_json::Value>,
) {
    let started = SystemTime::now();
    let mut stopping = exporter.stopping.clone();
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + METRICS_INTERVAL,
        METRICS_INTERVAL,
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let last = tokio::select! {
            _ = ticker.tick() => false,
            () = stopped(&mut stopping) => true,
        };
        let totals = lock(&metrics).clone();
        let payload = otlp::encode_metrics(
            &resource,
            &totals,
            &Readings {
                started,
                now: SystemTime::now(),
                connections: super::CONNECTIONS.load(Ordering::Relaxed),
                dropped_spans: dropped.spans.load(Ordering::Relaxed),
                dropped_logs: dropped.logs.load(Ordering::Relaxed),
            },
        );
        exporter.send(payload).await;
        if last {
            return;
        }
    }
}
