//! `<data_dir>/telemetry.json`: where telemetry goes, if anywhere.
//!
//! A file and not environment variables: every agent and terminal inherits the
//! daemon's environment, and the headers usually hold a collector's key. The
//! standard `OTEL_*` variables are deliberately not read, since a person sets
//! those for other programs.

use std::collections::BTreeMap;
use std::path::Path;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use url::{Host, Url};

/// The settings file's name inside the data directory.
const FILE: &str = "telemetry.json";

/// Headers the exporter and its HTTP client set themselves, or that steer the
/// connection. One from the file would replace the real one and break every
/// request, or make its length or its end ambiguous.
const RESERVED_HEADERS: [&str; 12] = [
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "expect",
    "host",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The file as written. No `Debug`: the headers hold secrets.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TelemetryFile {
    /// Base address; `/v1/traces`, `/v1/metrics` and `/v1/logs` are added.
    endpoint: Option<String>,
    traces_endpoint: Option<String>,
    metrics_endpoint: Option<String>,
    logs_endpoint: Option<String>,
    headers: BTreeMap<String, String>,
}

/// Checked settings. A signal without an address is not exported.
pub(super) struct Settings {
    pub(super) traces: Option<Url>,
    pub(super) metrics: Option<Url>,
    pub(super) logs: Option<Url>,
    pub(super) headers: HeaderMap,
}

/// Reads the settings. `None` means telemetry is off. An error never quotes
/// the file, which may hold a key.
pub(super) fn load(data_dir: &Path) -> Result<Option<Settings>, String> {
    match std::fs::read(data_dir.join(FILE)) {
        Ok(bytes) => parse(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("it could not be read ({})", error.kind())),
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Option<Settings>, String> {
    // serde's own message can quote a value, so only the place is reported.
    let file: TelemetryFile = serde_json::from_slice(bytes).map_err(|error| {
        format!(
            "it has a mistake or an unknown setting at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    let mut headers = HeaderMap::new();
    for (name, value) in &file.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "a header name is not valid".to_owned())?;
        // `HeaderName` is lowercase. The word quoted is this list's own.
        if let Some(reserved) = RESERVED_HEADERS
            .iter()
            .find(|reserved| name.as_str() == **reserved)
        {
            return Err(format!(
                "headers must not set {reserved}, which is part of how telemetry is sent"
            ));
        }
        let mut value =
            HeaderValue::from_str(value).map_err(|_| "a header value is not valid".to_owned())?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    let base = address("endpoint", file.endpoint.as_deref(), &headers)?;
    if base.as_ref().is_some_and(|url| url.query().is_some()) {
        return Err("endpoint must not have a query".to_owned());
    }
    let signal = |setting, own: &Option<String>, name: &str| {
        Ok::<_, String>(match address(setting, own.as_deref(), &headers)? {
            Some(url) => Some(url),
            None => base.as_ref().map(|base| {
                let mut url = base.clone();
                url.set_path(&format!("{}/v1/{name}", base.path().trim_end_matches('/')));
                url
            }),
        })
    };
    let traces = signal("traces_endpoint", &file.traces_endpoint, "traces")?;
    let metrics = signal("metrics_endpoint", &file.metrics_endpoint, "metrics")?;
    let logs = signal("logs_endpoint", &file.logs_endpoint, "logs")?;
    if traces.is_none() && metrics.is_none() && logs.is_none() {
        return Ok(None);
    }
    Ok(Some(Settings {
        traces,
        metrics,
        logs,
        headers,
    }))
}

/// Checks one address. Blank counts as not set.
fn address(setting: &str, value: Option<&str>, headers: &HeaderMap) -> Result<Option<Url>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let url = Url::parse(value).map_err(|_| format!("{setting} is not a valid address"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{setting} must start with http:// or https://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "{setting} must not contain a name or password; use headers"
        ));
    }
    if url.fragment().is_some() {
        return Err(format!("{setting} must not have a # part"));
    }
    // Headers carry the collector's key, so they never cross a network in the
    // clear.
    if url.scheme() == "http" && !headers.is_empty() && !is_loopback(&url) {
        return Err(format!(
            "{setting} must use https:// when headers are set, unless it is this computer"
        ));
    }
    Ok(Some(url))
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}
