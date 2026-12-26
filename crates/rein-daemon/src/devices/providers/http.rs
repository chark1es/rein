//! Talking to a device provider over HTTPS with its access token.
//!
//! The token goes to one address, never through a redirect, and never into
//! an error: what a provider or the HTTP client says is cut short and has the
//! token taken out before a person sees it.

use std::time::Duration;

use reqwest::{Method, Response, StatusCode};
use serde_json::Value;
use url::Url;

/// How long connecting to a provider may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest message shown from a provider, in characters.
const MESSAGE_MAX: usize = 300;
/// The largest JSON answer read.
const JSON_MAX: usize = 4 * 1024 * 1024;
/// The largest image or command output read.
pub const BODY_MAX: usize = 64 * 1024 * 1024;

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    /// The HTTP status, when the provider answered.
    pub status: Option<u16>,
    /// The provider's own error code, when it sent one.
    pub code: Option<String>,
    /// What to show.
    pub message: String,
}

impl ApiError {
    /// Whether the provider answered and refused, so nothing was done. Any
    /// other failure may have come after it did what was asked.
    pub fn refused(&self) -> bool {
        self.status
            .is_some_and(|status| (400..500).contains(&status))
    }

    /// Whether what was asked for is not there (any more).
    pub fn gone(&self) -> bool {
        self.status == Some(404)
    }

    fn unreachable(message: String) -> Self {
        Self {
            status: None,
            code: None,
            message,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Checks an address a token may be sent to and returns it: HTTPS, or plain
/// HTTP to this computer itself.
pub fn check_url(raw: &str) -> Result<Url, &'static str> {
    let url = Url::parse(raw.trim()).map_err(|_| "Type a full address, like https://…")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave the user name and password out of the address");
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("Type a full address, like https://…"),
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback => Ok(url),
        "http" => Err("Use https: the token would be readable on the network"),
        _ => Err("Type a full address, like https://…"),
    }
}

/// The client every provider shares.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        // A redirect would take the token to another address.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("the HTTP client builds from fixed options")
}

/// One address and the token for it.
#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    base: Url,
    token: String,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

/// One request.
pub struct Call<'a> {
    /// The method.
    pub method: Method,
    /// The path's segments, each encoded here.
    pub path: &'a [&'a str],
    /// Query parameters.
    pub query: &'a [(&'a str, &'a str)],
    /// A JSON body.
    pub body: Option<Value>,
    /// An extra header.
    pub header: Option<(&'static str, &'a str)>,
    /// How long the whole answer may take.
    pub timeout: Duration,
}

impl<'a> Call<'a> {
    /// A request without a body that may take 20 seconds.
    pub fn new(method: Method, path: &'a [&'a str]) -> Self {
        Self {
            method,
            path,
            query: &[],
            body: None,
            header: None,
            timeout: Duration::from_secs(20),
        }
    }
}

impl Api {
    /// `base` passed [`check_url`].
    pub fn new(client: reqwest::Client, base: Url, token: String) -> Self {
        Self {
            client,
            base,
            token,
        }
    }

    /// The token, for a socket or a command that needs it.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The address of `path` under this one.
    pub fn url(&self, path: &[&str], query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        url.set_fragment(None);
        url.set_query(None);
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().extend(path);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    /// The same address for a WebSocket.
    pub fn socket_url(&self, path: &[&str], query: &[(&str, &str)]) -> String {
        let url = self.url(path, query).to_string();
        match url.strip_prefix("https") {
            Some(rest) => format!("wss{rest}"),
            None => format!("ws{}", url.strip_prefix("http").unwrap_or(&url)),
        }
    }

    /// Takes the token out of `text` and cuts it to what is worth showing.
    fn clean(&self, text: &str) -> String {
        let text = if self.token.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.token, "[token]")
        };
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MESSAGE_MAX)
            .collect()
    }

    fn host(&self) -> &str {
        self.base.host_str().unwrap_or("the provider")
    }

    /// Sends `call` and answers once the headers are in; a status outside
    /// 200 to 299 is an error in the provider's words.
    pub async fn open(&self, call: Call<'_>) -> Result<Response, ApiError> {
        let mut request = self
            .client
            .request(call.method, self.url(call.path, call.query))
            .bearer_auth(&self.token)
            .timeout(call.timeout);
        if let Some((name, value)) = call.header {
            request = request.header(name, value);
        }
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|error| {
            // The client's own text has the address in it, not the reason.
            ApiError::unreachable(if error.is_timeout() {
                format!("{} did not answer in time", self.host())
            } else {
                format!("{} could not be reached", self.host())
            })
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = self.read(response, JSON_MAX).await.unwrap_or_default();
        Err(self.refusal(status, &body))
    }

    fn refusal(&self, status: StatusCode, body: &[u8]) -> ApiError {
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        // Simlock sends `error`, Expo a list of `errors`.
        let error = body
            .get("error")
            .filter(|error| error.is_object())
            .or_else(|| body.get("errors")?.get(0));
        let text = |key: &str| {
            error
                .and_then(|error| error.get(key)?.as_str())
                .map(|text| self.clean(text))
                .filter(|text| !text.is_empty())
        };
        let message = text("message").unwrap_or_else(|| match status.as_u16() {
            401 | 403 => format!("{} refused the access token", self.host()),
            code => format!("{} answered HTTP {code}", self.host()),
        });
        ApiError {
            status: Some(status.as_u16()),
            code: text("code"),
            message,
        }
    }

    /// Reads a body of at most `max` bytes.
    pub async fn read(&self, mut response: Response, max: usize) -> Result<Vec<u8>, ApiError> {
        let cut = || ApiError::unreachable(format!("{} stopped answering", self.host()));
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| cut())? {
            if body.len() + chunk.len() > max {
                return Err(ApiError::unreachable(format!(
                    "{} sent more than rein reads",
                    self.host()
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Sends `call` and reads a JSON answer; an empty one is `null`.
    pub async fn json(&self, call: Call<'_>) -> Result<Value, ApiError> {
        let response = self.open(call).await?;
        let body = self.read(response, JSON_MAX).await?;
        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::unreachable(format!("{} sent an answer rein can't read", self.host()))
        })
    }

    /// Sends `call` and reads its body, at most [`BODY_MAX`].
    pub async fn bytes(&self, call: Call<'_>) -> Result<Vec<u8>, ApiError> {
        let response = self.open(call).await?;
        self.read(response, BODY_MAX).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(base: &str) -> Api {
        Api::new(client(), check_url(base).unwrap(), "slk_secret".into())
    }

    #[test]
    fn a_token_only_goes_over_https_or_to_this_computer() {
        for good in [
            "https://pool.example.com",
            "http://127.0.0.1:4700",
            "http://localhost:4700/",
            "http://[::1]:4700",
        ] {
            assert!(check_url(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "pool.example.com",
            "http://pool.example.com",
            "http://192.168.1.20:4701",
            "http://localhost.example.com",
            "https://me:pass@pool.example.com",
            "file:///etc/passwd",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_path_is_encoded_and_keeps_the_base_path() {
        let api = api("https://example.com/simlock/");
        assert_eq!(
            api.url(&["v1", "leases", "a/b?c"], &[("wait", "30")])
                .as_str(),
            "https://example.com/simlock/v1/leases/a%2Fb%3Fc?wait=30"
        );
        assert_eq!(api.socket_url(&["v1"], &[]), "wss://example.com/simlock/v1");
    }

    #[test]
    fn a_refusal_is_the_providers_own_words_without_the_token() {
        let api = api("https://pool.example.com");
        let simlock = api.refusal(
            StatusCode::CONFLICT,
            br#"{"error":{"code":"REQUESTER_ALREADY_LEASED","message":"slk_secret holds a lease"}}"#,
        );
        assert_eq!(simlock.code.as_deref(), Some("REQUESTER_ALREADY_LEASED"));
        assert_eq!(simlock.message, "[token] holds a lease");
        assert!(simlock.refused());
        let expo = api.refusal(
            StatusCode::BAD_REQUEST,
            br#"{"errors":[{"code":"VALIDATION","message":"Not enabled"}]}"#,
        );
        assert_eq!(expo.message, "Not enabled");
        let proxy = api.refusal(StatusCode::BAD_GATEWAY, b"<html>");
        assert_eq!(proxy.message, "pool.example.com answered HTTP 502");
        assert!(!proxy.refused());
        assert!(!format!("{api:?}").contains("slk_secret"));
    }
}
