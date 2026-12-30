//! Optional OpenTelemetry export (`docs/telemetry.md`).
//!
//! Off unless `<data_dir>/telemetry.json` names an endpoint. While it is off,
//! every call here is one atomic load.
//!
//! What may leave this computer is fixed by the types, not by review: every
//! text in a span, metric or log record is a `&'static str`, so only words
//! compiled into the daemon can be exported. A prompt, path, id, error text or
//! secret exists only at run time and has no way in. Lines the daemon logs
//! through `tracing` are therefore exported as their level, module and line
//! number, without their message or field values.
//!
//! Recording never waits: spans and logs go into bounded queues that drop what
//! does not fit, and metrics are added up in place. A slow or missing
//! collector costs telemetry, never a request or a turn.

mod config;
mod export;
mod otlp;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rein_protocol::{ClientRequest, HarnessKind, ProtoError, ProtoErrorCode, TurnStatus};
use tracing::Metadata;
use tracing::subscriber::Interest;
use tracing_subscriber::layer::{Context, Filter, Layer};
use tracing_subscriber::registry::LookupSpan;

use config::Settings;
use export::{Recorder, Session};
use otlp::{LogRecord, Span, SpanIds, SpanKind, Value};

/// Whether this process exports telemetry right now.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Where records go. Set once, by [`start`].
static RECORDER: OnceLock<Recorder> = OnceLock::new();

/// Open client connections, counted whether or not telemetry is on.
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);

/// How long a stop waits for the last records to reach the collector. Short:
/// the whole stop has to fit the desktop shell's quit budget (3.5 s).
const FLUSH_WAIT: Duration = Duration::from_millis(750);

fn recorder() -> Option<&'static Recorder> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    RECORDER.get()
}

/// Running exporters. [`Telemetry::shutdown`] sends what is still queued.
pub(crate) struct Telemetry(Session);

/// Starts exporting when `<data_dir>/telemetry.json` asks for it.
///
/// `launched` is when the daemon began starting; the start becomes the first
/// span. A file that cannot be used is reported in the daemon's own log and
/// leaves telemetry off: it never stops the daemon from starting.
pub(crate) fn start(data_dir: &Path, launched: SystemTime) -> Option<Telemetry> {
    let settings = match config::load(data_dir) {
        Ok(settings) => settings?,
        Err(reason) => {
            tracing::warn!(%reason, "telemetry.json was not used; telemetry export is off");
            return None;
        }
    };
    let (traces, metrics, logs) = (
        settings.traces.is_some(),
        settings.metrics.is_some(),
        settings.logs.is_some(),
    );
    let session = match claim(&RECORDER, settings) {
        // Only one daemon in a process exports.
        Ok(session) => session?,
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "telemetry export could not start");
            return None;
        }
    };
    ENABLED.store(true, Ordering::Release);
    // The log layer answered "never" for every callsite seen so far.
    tracing::callsite::rebuild_interest_cache();
    tracing::info!(traces, metrics, logs, "exporting telemetry");
    if let Some(recorder) = recorder() {
        let ids = SpanIds::random();
        recorder.span(Span {
            name: "daemon.start",
            kind: SpanKind::Internal,
            ids,
            start: launched,
            end: SystemTime::now(),
            failed: false,
            attributes: Vec::new(),
        });
        recorder.log(LogRecord::operation(tracing::Level::INFO, "daemon started").within(ids));
    }
    Some(Telemetry(session))
}

/// Takes `slot`, and only then starts the export tasks. `None` when another
/// start holds it: that caller never had a task, so it sends nothing.
fn claim(slot: &OnceLock<Recorder>, settings: Settings) -> reqwest::Result<Option<Session>> {
    let (recorder, exports) = export::prepare(settings)?;
    Ok(slot.set(recorder).is_ok().then(|| exports.start()))
}

impl Telemetry {
    /// Stops recording and sends what is queued, for at most [`FLUSH_WAIT`].
    pub(crate) async fn shutdown(self) {
        if let Some(recorder) = recorder() {
            recorder.log(LogRecord::operation(tracing::Level::INFO, "daemon stopped"));
        }
        ENABLED.store(false, Ordering::Release);
        tracing::callsite::rebuild_interest_cache();
        self.0.finish(FLUSH_WAIT).await;
    }
}

/// Counts one open client connection until dropped.
pub(crate) struct ConnectionGuard(());

/// Counts a client connection as open.
pub(crate) fn connection_opened() -> ConnectionGuard {
    CONNECTIONS.fetch_add(1, Ordering::Relaxed);
    ConnectionGuard(())
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        CONNECTIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Times one client request, from its frame being read to its answer.
///
/// Holds nothing and does nothing while telemetry is off.
pub(crate) struct RequestTimer {
    started: Option<Instant>,
    method: &'static str,
    outcome: Option<&'static str>,
}

impl RequestTimer {
    /// Starts timing, when telemetry is on.
    pub(crate) fn start() -> Self {
        Self {
            started: recorder().map(|_| Instant::now()),
            method: "invalid",
            outcome: None,
        }
    }

    /// Notes which request this is. Only its kind is kept, never its fields.
    pub(crate) fn name(&mut self, request: &ClientRequest) {
        if self.started.is_some() {
            self.method = request_method(request);
        }
    }

    /// Notes how the request ended. Only the error's class is kept.
    pub(crate) fn outcome<T>(&mut self, result: &Result<T, ProtoError>) {
        match result {
            Ok(_) if self.started.is_some() => self.outcome = Some("ok"),
            Ok(_) => {}
            Err(error) => self.refused(error),
        }
    }

    /// Notes that the request was answered with `error`. Only its class is
    /// kept.
    pub(crate) fn refused(&mut self, error: &ProtoError) {
        if self.started.is_some() {
            self.outcome = Some(error_class(error.code));
        }
    }

    /// A timer that notes as if telemetry were on, without turning it on for
    /// the other tests in the process.
    #[cfg(test)]
    pub(crate) fn noting() -> Self {
        Self {
            started: Some(Instant::now()),
            ..Self::start()
        }
    }

    /// The method and outcome noted so far.
    #[cfg(test)]
    pub(crate) fn noted(&self) -> (&'static str, Option<&'static str>) {
        (self.method, self.outcome)
    }

    /// Records the request. `replied` is false when the connection's lane has
    /// no answer to send: another task sends it, or it was already streamed.
    pub(crate) fn finish(self, replied: bool) {
        let (Some(started), Some(recorder)) = (self.started, recorder()) else {
            return;
        };
        let outcome = self
            .outcome
            .unwrap_or(if replied { "error" } else { "deferred" });
        let took = started.elapsed();
        let failed = outcome == "internal";
        let ids = SpanIds::random();
        recorder.request(self.method, outcome, took);
        recorder.span(Span {
            name: self.method,
            kind: SpanKind::Server,
            ids,
            start: before_now(took),
            end: SystemTime::now(),
            failed,
            attributes: vec![("rein.outcome", Value::Text(outcome))],
        });
        if failed {
            recorder.log(
                LogRecord::operation(tracing::Level::WARN, "request failed")
                    .with("rein.request.method", Value::Text(self.method))
                    .within(ids),
            );
        }
    }
}

/// Records a finished agent turn.
pub(crate) fn turn_finished(harness: HarnessKind, status: TurnStatus, took: Duration) {
    let Some(recorder) = recorder() else {
        return;
    };
    let (harness, outcome) = (harness.slug(), turn_outcome(status));
    let failed = status == TurnStatus::Failed;
    let ids = SpanIds::random();
    recorder.turn(harness, outcome, took);
    recorder.span(Span {
        name: "agent.turn",
        kind: SpanKind::Internal,
        ids,
        start: before_now(took),
        end: SystemTime::now(),
        failed,
        attributes: vec![
            ("rein.harness", Value::Text(harness)),
            ("rein.outcome", Value::Text(outcome)),
        ],
    });
    let level = if failed {
        tracing::Level::WARN
    } else {
        tracing::Level::INFO
    };
    recorder.log(
        LogRecord::operation(level, "agent turn finished")
            .with("rein.harness", Value::Text(harness))
            .with("rein.outcome", Value::Text(outcome))
            .within(ids),
    );
}

fn before_now(took: Duration) -> SystemTime {
    let now = SystemTime::now();
    now.checked_sub(took).unwrap_or(now)
}

fn turn_outcome(status: TurnStatus) -> &'static str {
    match status {
        TurnStatus::Completed => "completed",
        TurnStatus::Failed => "failed",
        TurnStatus::Interrupted => "interrupted",
        TurnStatus::TokenLimit => "token_limit",
        TurnStatus::TurnLimit => "turn_limit",
    }
}

fn error_class(code: ProtoErrorCode) -> &'static str {
    match code {
        ProtoErrorCode::InvalidRequest => "invalid_request",
        ProtoErrorCode::Unauthorized => "unauthorized",
        ProtoErrorCode::Forbidden => "forbidden",
        ProtoErrorCode::NotFound => "not_found",
        ProtoErrorCode::Conflict => "conflict",
        ProtoErrorCode::Unsupported => "unsupported",
        ProtoErrorCode::NotImplemented => "not_implemented",
        ProtoErrorCode::RateLimited => "rate_limited",
        ProtoErrorCode::DeliveryUnclear => "delivery_unclear",
        ProtoErrorCode::OriginUnavailable => "origin_unavailable",
        ProtoErrorCode::PrWatchesUnavailable => "pr_watches_unavailable",
        ProtoErrorCode::Internal => "internal",
    }
}

/// The wire name of a request's kind, such as `get_thread`.
///
/// A derived `Debug` writes the variant's name first, in one piece. The
/// writer takes that piece and refuses the next, so no field is ever
/// formatted. Names are kept for the life of the process; there are only as
/// many as the enum has variants.
fn request_method(request: &ClientRequest) -> &'static str {
    struct FirstPiece(Option<String>);

    impl std::fmt::Write for FirstPiece {
        fn write_str(&mut self, piece: &str) -> std::fmt::Result {
            if self.0.is_some() {
                return Err(std::fmt::Error);
            }
            self.0 = Some(piece.to_owned());
            Ok(())
        }
    }

    static NAMES: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);

    let request = match request {
        ClientRequest::Once { request, .. } => &**request,
        request => request,
    };
    let mut first = FirstPiece(None);
    // The error is the writer refusing the second piece.
    let _ = write!(first, "{request:?}");
    let variant = first.0.unwrap_or_default();
    if variant.is_empty() || !variant.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return "unknown";
    }
    let mut name = String::with_capacity(variant.len() + 8);
    for letter in variant.chars() {
        if letter.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(letter.to_ascii_lowercase());
    }
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let names = names.get_or_insert_with(HashSet::new);
    if let Some(known) = names.get(name.as_str()) {
        return known;
    }
    let name: &'static str = Box::leak(name.into_boxed_str());
    names.insert(name);
    name
}

/// The `tracing` layer that exports the daemon's own log lines.
///
/// Installed in every daemon, and interested in nothing until [`start`].
pub(crate) fn log_layer<S>() -> impl Layer<S>
where
    S: tracing::Subscriber + for<'span> LookupSpan<'span>,
{
    Layer::<S>::with_filter(LogLayer, LogGate)
}

struct LogLayer;

impl<S: tracing::Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
        if let Some(recorder) = recorder() {
            recorder.log(LogRecord::line(event.metadata()));
        }
    }
}

/// Lets rein's own events at `info` and above through while logs are exported.
struct LogGate;

impl LogGate {
    fn open(metadata: &Metadata<'_>) -> bool {
        exports_line(metadata) && recorder().is_some_and(Recorder::exports_logs)
    }
}

/// Whether a log line may be exported at all: an event from one of rein's own
/// crates, at `info` or above. The exporter's own lines are left out, so a
/// failing collector is never sent the news that it is failing.
fn exports_line(metadata: &Metadata<'_>) -> bool {
    let target = metadata.target();
    metadata.is_event()
        && *metadata.level() <= tracing::Level::INFO
        && target.starts_with("rein_")
        && !target.starts_with(module_path!())
}

impl<S> Filter<S> for LogGate {
    fn enabled(&self, metadata: &Metadata<'_>, _context: &Context<'_, S>) -> bool {
        Self::open(metadata)
    }

    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        if Self::open(metadata) {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn max_level_hint(&self) -> Option<tracing_subscriber::filter::LevelFilter> {
        Some(tracing_subscriber::filter::LevelFilter::INFO)
    }
}
