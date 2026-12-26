//! Signing in to MCP servers that need OAuth (ADR-265).
//!
//! rein is the OAuth client here; the server rein offers to outside agents is
//! another thing and lives in the daemon. This follows the MCP authorization
//! specification of 2026-07-28: protected-resource metadata (RFC 9728),
//! authorization-server metadata (RFC 8414, OpenID Connect discovery), dynamic
//! client registration (RFC 7591), PKCE with S256, `state`, the `resource`
//! parameter (RFC 8707) and the issuer of the answer (RFC 9207).
//!
//! One [`ServerAuth`] per server holds everything about its sign-in:
//!
//! - **The grant** lives in the [`SecretStore`] under the server's id, never in
//!   the registry, a view, an event or a log. It counts only for the exact URL
//!   it was made for, and only the server's own transport asks for its token.
//! - **One refresh at a time.** A refresh runs in a task of its own, so a call
//!   that is cancelled while it waits loses nothing: the server may already
//!   have spent the old refresh token. The new grant is saved before any of it
//!   is used.
//! - **Every address a server names is untrusted.** [`checked_url`] and
//!   [`GuardedResolver`] decide where a request may go, and no redirect is
//!   followed. A proxy carries the request there and proves nothing about it
//!   ([`Proxies`]).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::Utc;
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use rein_protocol::{McpSignIn, McpSignInState};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::{CancellationToken, DropGuard};
use url::{Host, Url, form_urlencoded};

use crate::references::{MIN_LIVE_LEN, live_values, redact_values, walk_json};
use crate::secrets::{SecretError, SecretStore, secret_id};
use crate::upstream::http::{describe, http_client_builder, read_body, same_origin};
use crate::upstream::{UpstreamError, UpstreamManager};

/// How long one request to a metadata, registration or token endpoint takes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long finding out where to sign in may take in all, so the client that
/// asked still gets an answer.
const BEGIN_TIMEOUT: Duration = Duration::from_secs(25);
/// How long a sign-in waits for the person.
const SIGN_IN_TTL: Duration = Duration::from_secs(10 * 60);
/// Metadata and token answers are small JSON; nothing larger is held.
const MAX_ANSWER_BYTES: usize = 256 * 1024;
/// The longest token accepted.
const MAX_TOKEN_BYTES: usize = 16 * 1024;
/// A token is refreshed this long before it expires (half its life at most).
const REFRESH_MARGIN: i64 = 60;
/// How long an early refresh that failed is left alone while the token it
/// would replace still works.
const REFRESH_RETRY: Duration = Duration::from_secs(30);
/// The most characters one secret-store entry gets: Windows' Credential
/// Manager holds 2560 bytes of UTF-16 at most, and a grant can be longer.
const STORE_PART_CHARS: usize = 1000;
/// The scope that asks an OpenID provider for a refresh token.
const OFFLINE_ACCESS: &str = "offline_access";

/// Why a sign-in could not be started or finished. Safe to show: it never
/// holds a token, a code or an address with a query.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SignInError(String);

impl SignInError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

// ---------------------------------------------------------------------------
// Where a request may go
// ---------------------------------------------------------------------------

/// How near an address is. A server may name addresses as near as the one it
/// answered from itself, never nearer: one on the internet cannot send rein
/// to a computer in the person's network, or to this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reach {
    Public,
    Private,
    Loopback,
}

/// How near `ip` is, or `None` when no server may ever name it. After IANA's
/// special-purpose address registries: what they set aside is private or
/// refused, and the rest is public only where addresses are given out at all.
fn reach_of(ip: IpAddr) -> Option<Reach> {
    match ip.to_canonical() {
        IpAddr::V4(ip) => reach_of_v4(ip),
        IpAddr::V6(ip) => reach_of_v6(ip),
    }
}

fn reach_of_v4(ip: Ipv4Addr) -> Option<Reach> {
    match ip.octets() {
        [127, ..] => Some(Reach::Loopback),
        [10, ..] | [172, 16..=31, ..] | [192, 168, ..] => Some(Reach::Private),
        // Carrier NAT, and every tailnet address.
        [100, 64..=127, ..] => Some(Reach::Private),
        // "This network", and link-local, where clouds serve a machine's
        // credentials.
        [0, ..] | [169, 254, ..] => None,
        // Protocol assignments, the retired 6to4 relays, and documentation.
        [192, 0, 0 | 2, _] | [192, 88, 99, _] | [198, 51, 100, _] | [203, 0, 113, _] => None,
        _ if is_benchmark(ip) => None,
        // Multicast, reserved and broadcast.
        [224..=255, ..] => None,
        _ => Some(Reach::Public),
    }
}

/// 198.18.0.0/15, set aside for testing network devices. In practice VPN and
/// proxy apps answer every name with an address from it and carry the
/// connection themselves (Clash, Surge and sing-box call it fake IP).
fn is_benchmark(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [198, 18 | 19, ..])
}

fn reach_of_v6(ip: Ipv6Addr) -> Option<Reach> {
    let embedded = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        reach_of_v4(Ipv4Addr::new(a, b, c, d))
    };
    match ip.segments() {
        [0, 0, 0, 0, 0, 0, 0, 1] => Some(Reach::Loopback),
        // Forms that carry an IPv4 address are as near as that one:
        // IPv4-compatible (`::` is 0.0.0.0), IPv4-translated, NAT64 and 6to4.
        [0, 0, 0, 0, 0, 0, high, low]
        | [0, 0, 0, 0, 0xffff, 0, high, low]
        | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
        | [0x2002, high, low, ..] => embedded(high, low),
        // fc00::/7 unique local, fec0::/10 its retired predecessor.
        [0xfc00..=0xfdff | 0xfec0..=0xfeff, ..] => Some(Reach::Private),
        // Protocol assignments (Teredo, which carries an IPv4 address,
        // benchmarking and ORCHID among them) and documentation.
        [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x3fff, 0..=0x0fff, ..] => None,
        // Global unicast. Outside it are link-local, multicast, local-use
        // NAT64 (64:ff9b:1::/48), discard-only, segment routing, and what
        // nobody was given.
        [0x2000..=0x3fff, ..] => Some(Reach::Public),
        _ => None,
    }
}

/// How near a URL's host is when the URL itself says so: an address or a
/// `localhost` name. `Ok(None)` is a name DNS has yet to answer for.
fn literal_reach(url: &Url) -> Result<Option<Reach>, ()> {
    match url.host() {
        Some(Host::Ipv4(ip)) => reach_of(ip.into()).map(Some).ok_or(()),
        Some(Host::Ipv6(ip)) => reach_of(ip.into()).map(Some).ok_or(()),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            Ok((name == "localhost" || name.ends_with(".localhost")).then_some(Reach::Loopback))
        }
        None => Err(()),
    }
}

/// Parses an address a server named and refuses one rein must not use:
/// anything but `https` (plain `http` only within this computer), one with a
/// user name in it, and one nearer than `reach`.
fn checked_url(text: &str, reach: Reach) -> Result<Url, SignInError> {
    let refused = |why: &str| {
        SignInError::new(format!(
            "the server names a sign-in address rein does not use: {why}"
        ))
    };
    let url = Url::parse(text).map_err(|_| refused("it is not a web address"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refused("it carries a user name"));
    }
    if url.fragment().is_some() {
        return Err(refused("it has a fragment"));
    }
    let near = literal_reach(&url).map_err(|()| refused("it is not a public address"))?;
    if near.is_some_and(|near| near > reach) {
        return Err(refused("it is an address in a private network"));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if near == Some(Reach::Loopback) => Ok(url),
        "http" => Err(refused("it is not encrypted (https)")),
        _ => Err(refused("it is not a web address")),
    }
}

/// The proxies this computer sends requests through, read the way reqwest
/// reads them for every other request.
///
/// A proxy is a hop the person chose: its own name may lead anywhere, this
/// computer included. It is never evidence of where a server is.
struct Proxies(Matcher);

impl Proxies {
    fn system() -> Self {
        Self(Matcher::from_system())
    }

    /// The proxy that carries a request to `url`, if one does.
    fn carrying(&self, url: &Url) -> Option<Intercept> {
        self.0.intercept(&url.as_str().parse::<Uri>().ok()?)
    }

    /// The client `builder` makes for requests to `url`. The proxy is decided
    /// here and set, so what was checked is what the client does.
    fn client(
        &self,
        builder: reqwest::ClientBuilder,
        url: &Url,
    ) -> Result<reqwest::Client, SignInError> {
        let failed = |error| {
            SignInError::new(format!(
                "could not build an HTTP client: {}",
                describe(error)
            ))
        };
        let mut builder = builder.no_proxy();
        if let Some(carrier) = self.carrying(url) {
            let mut proxy = reqwest::Proxy::all(carrier.uri().to_string()).map_err(failed)?;
            if let Some(auth) = carrier.basic_auth() {
                proxy = proxy.custom_http_auth(auth.clone());
            }
            builder = builder.proxy(proxy);
        }
        builder.build().map_err(failed)
    }
}

/// A resolver that answers only with addresses `reach` allows. The addresses
/// checked are the ones connected to, so a name that resolves differently
/// the second time (DNS rebinding) gains nothing.
struct GuardedResolver(Reach);

impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(guarded_lookup(name.as_str().to_owned(), self.0))
    }
}

async fn guarded_lookup(
    name: String,
    reach: Reach,
) -> Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> {
    let allowed: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
        .await?
        .filter(|address| match address.ip().to_canonical() {
            // A VPN or proxy app stands in for the server, for this name as
            // for any other. Written as a number it is refused.
            IpAddr::V4(ip) if is_benchmark(ip) => true,
            ip => reach_of(ip).is_some_and(|near| near <= reach),
        })
        .collect();
    if allowed.is_empty() {
        return Err("its name leads to an address in a private network".into());
    }
    Ok(Box::new(allowed.into_iter()))
}

/// Sends metadata, registration and token requests: no redirect is followed,
/// and names resolve through [`GuardedResolver`].
///
/// Behind a proxy the only name this computer resolves is the proxy's own,
/// which the server did not choose, so there the ordinary resolver answers.
/// [`checked_url`] has refused near addresses written as such either way.
struct Guarded<'a> {
    reach: Reach,
    proxies: &'a Proxies,
}

impl Guarded<'_> {
    /// The client for one request to `url`. One each, because whether a proxy
    /// carries it depends on the URL.
    fn client(&self, url: &Url) -> Result<reqwest::Client, SignInError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT);
        if self.proxies.carrying(url).is_none() {
            builder = builder.dns_resolver(Arc::new(GuardedResolver(self.reach)));
        }
        self.proxies.client(builder, url)
    }
}

/// A host for a message or the sign-in card, with its port when it has one.
fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("?");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Sends one request and reads its JSON object, if that is what came back.
async fn answer(
    request: reqwest::RequestBuilder,
    url: &Url,
) -> Result<(StatusCode, Option<serde_json::Map<String, Value>>), SignInError> {
    let failed =
        |why: String| SignInError::new(format!("{} could not be reached: {why}", host_label(url)));
    let response = request
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| failed(describe(error)))?;
    let status = response.status();
    let body = read_body(response, MAX_ANSWER_BYTES, false)
        .await
        .map_err(|error| failed(error.to_string()))?;
    Ok((status, serde_json::from_str(&body).ok()))
}

// ---------------------------------------------------------------------------
// The challenge
// ---------------------------------------------------------------------------

/// What a server that refused a request asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Challenge {
    /// Where its protected-resource metadata is, when it says.
    metadata: Option<String>,
    /// The scopes the request needed.
    scope: Option<String>,
    /// The token is good but lacks a scope: only a new sign-in helps.
    pub(crate) step_up: bool,
}

/// The challenge in a response, when signing in could answer it: a 401 that
/// does not insist on another scheme, or a 403 for a missing scope.
pub(crate) fn challenge(response: &reqwest::Response) -> Option<Challenge> {
    let headers: Vec<&str> = response
        .headers()
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    challenge_from(response.status(), &headers)
}

fn challenge_from(status: StatusCode, headers: &[&str]) -> Option<Challenge> {
    if status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN {
        return None;
    }
    let params = headers.iter().find_map(|header| bearer_params(header));
    if status == StatusCode::FORBIDDEN {
        let params = params?;
        return (params.get("error").map(String::as_str) == Some("insufficient_scope")).then(
            || Challenge {
                metadata: params.get("resource_metadata").cloned(),
                scope: params.get("scope").cloned(),
                step_up: true,
            },
        );
    }
    match params {
        Some(params) => Some(Challenge {
            metadata: params.get("resource_metadata").cloned(),
            scope: params.get("scope").cloned(),
            step_up: false,
        }),
        None if headers.is_empty() => Some(Challenge::default()),
        None => None,
    }
}

/// The parameters of the first `Bearer` challenge in one `WWW-Authenticate`
/// header, which may list several schemes. Names are lowercased.
fn bearer_params(header: &str) -> Option<BTreeMap<String, String>> {
    let mut rest = header;
    let mut bearer: Option<BTreeMap<String, String>> = None;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ',']);
        if rest.is_empty() {
            return bearer;
        }
        let end = rest.find([' ', '\t', ',', '=']).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        if let Some(value) = after.trim_start_matches([' ', '\t']).strip_prefix('=') {
            let (value, next) = auth_value(value.trim_start_matches([' ', '\t']));
            if let Some(params) = &mut bearer {
                params.entry(word.to_ascii_lowercase()).or_insert(value);
            }
            rest = next;
        } else {
            // A word with no `=` starts the next scheme's challenge.
            if bearer.is_some() {
                return bearer;
            }
            if word.eq_ignore_ascii_case("bearer") {
                bearer = Some(BTreeMap::new());
            }
            rest = after;
        }
    }
}

/// One parameter value, quoted or not, and what follows it.
fn auth_value(text: &str) -> (String, &str) {
    let Some(quoted) = text.strip_prefix('"') else {
        let end = text.find([' ', '\t', ',']).unwrap_or(text.len());
        return (text[..end].to_owned(), &text[end..]);
    };
    let mut value = String::new();
    let mut escaped = false;
    for (index, character) in quoted.char_indices() {
        match character {
            _ if escaped => {
                value.push(character);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => return (value, &quoted[index + 1..]),
            _ => value.push(character),
        }
    }
    (value, "")
}

// ---------------------------------------------------------------------------
// Discovery and registration
// ---------------------------------------------------------------------------

/// The authorization server a sign-in goes to, from its checked metadata.
#[derive(Debug)]
struct AuthorizationServer {
    /// Exactly as the metadata writes it: answers are compared with it.
    issuer: String,
    authorization_endpoint: Url,
    token_endpoint: Url,
    registration_endpoint: Option<Url>,
    /// Its answers carry `iss` (RFC 9207), so one without it is refused.
    sends_issuer: bool,
    /// It takes a client without a secret.
    public_clients: bool,
    /// It takes a client secret in the request body.
    secret_in_body: bool,
    offline_access: bool,
}

/// Everything a sign-in needs to know before the person is asked.
#[derive(Debug)]
struct Discovery {
    server: AuthorizationServer,
    /// The `resource` a token is asked for.
    resource: String,
    /// The scopes to ask for, unless the challenge named some.
    scopes: Option<String>,
}

fn strings(value: Option<&Value>) -> Option<Vec<&str>> {
    value?
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
}

/// `url` with a well-known suffix put before its path, as RFC 8414 and
/// RFC 9728 do. Its query is left out: it can carry a key.
fn well_known(url: &Url, suffix: &str, with_path: bool) -> Url {
    let mut target = url.clone();
    target.set_query(None);
    target.set_fragment(None);
    let path = url.path().trim_end_matches('/');
    target.set_path(&format!(
        "/.well-known/{suffix}{}",
        if with_path { path } else { "" }
    ));
    target
}

/// The server's canonical URI (RFC 8707): no query, no fragment, and no
/// slash where the path is only that.
fn canonical_resource(url: &Url) -> String {
    let mut url = url.clone();
    url.set_query(None);
    url.set_fragment(None);
    let text = url.to_string();
    if url.path() == "/" {
        text.trim_end_matches('/').to_owned()
    } else {
        text
    }
}

/// Whether metadata for `resource` speaks for the server at `url`: the same
/// origin, and the same path or one above it. Many servers name their origin.
fn covers(resource: &Url, url: &Url) -> bool {
    let above = resource.path().trim_end_matches('/');
    same_origin(resource, url)
        && url
            .path()
            .strip_prefix(above)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// One metadata document, or `None` when there is none at that address.
async fn metadata(
    http: &Guarded<'_>,
    url: &Url,
) -> Result<Option<serde_json::Map<String, Value>>, SignInError> {
    let (status, body) = answer(http.client(url)?.get(url.clone()), url).await?;
    Ok(body.filter(|_| status == StatusCode::OK))
}

/// Finds where to sign in to the server at `url` (MCP authorization server
/// discovery).
async fn discover(
    http: &Guarded<'_>,
    url: &Url,
    challenge: &Challenge,
) -> Result<Discovery, SignInError> {
    let reach = http.reach;
    let candidates = match &challenge.metadata {
        Some(named) => vec![checked_url(named, reach)?],
        None => {
            let mut candidates = vec![well_known(url, "oauth-protected-resource", true)];
            if url.path() != "/" {
                candidates.push(well_known(url, "oauth-protected-resource", false));
            }
            candidates
        }
    };
    let mut document = None;
    for candidate in &candidates {
        document = metadata(http, candidate).await?;
        if document.is_some() {
            break;
        }
    }
    let Some(document) = document else {
        // A server from before protected-resource metadata is its own
        // authorization server (MCP 2025-03-26). Nothing named an issuer, so
        // the one its own origin states is taken, whatever its last slash.
        let mut origin = url.clone();
        origin.set_path("/");
        origin.set_query(None);
        let server = authorization_server(http, &origin, |issuer| {
            issuer.trim_end_matches('/') == origin.as_str().trim_end_matches('/')
        })
        .await?;
        return Ok(Discovery {
            server,
            resource: canonical_resource(url),
            scopes: None,
        });
    };
    let resource = document
        .get("resource")
        .and_then(Value::as_str)
        .ok_or_else(|| SignInError::new("the server's sign-in metadata names no resource"))?;
    if !Url::parse(resource).is_ok_and(|named| named.fragment().is_none() && covers(&named, url)) {
        return Err(SignInError::new(
            "the server's sign-in metadata is about another server",
        ));
    }
    let issuer = strings(document.get("authorization_servers"))
        .and_then(|servers| servers.first().copied())
        .ok_or_else(|| {
            SignInError::new("the server's sign-in metadata names no authorization server")
        })?;
    let issuer_url = checked_url(issuer, reach)?;
    let server = authorization_server(http, &issuer_url, |stated| stated == issuer).await?;
    Ok(Discovery {
        server,
        resource: resource.to_owned(),
        scopes: strings(document.get("scopes_supported"))
            .filter(|scopes| !scopes.is_empty())
            .map(|scopes| scopes.join(" ")),
    })
}

/// Reads an authorization server's metadata from the places the
/// specification lists, in its order. `is_issuer` compares the issuer it
/// states with the one it was looked up by; a document that states another
/// is never used.
async fn authorization_server(
    http: &Guarded<'_>,
    issuer: &Url,
    is_issuer: impl Fn(&str) -> bool,
) -> Result<AuthorizationServer, SignInError> {
    let mut candidates = vec![
        well_known(issuer, "oauth-authorization-server", true),
        well_known(issuer, "openid-configuration", true),
    ];
    if issuer.path() != "/" {
        let mut appended = issuer.clone();
        appended.set_query(None);
        appended.set_path(&format!(
            "{}/.well-known/openid-configuration",
            issuer.path().trim_end_matches('/')
        ));
        candidates.push(appended);
    }
    let mut mismatch = false;
    for candidate in &candidates {
        let Some(document) = metadata(http, candidate).await? else {
            continue;
        };
        match document.get("issuer").and_then(Value::as_str) {
            Some(stated) if is_issuer(stated) => {
                return parse_authorization_server(stated, &document, http.reach);
            }
            _ => mismatch = true,
        }
    }
    let host = host_label(issuer);
    Err(SignInError::new(if mismatch {
        format!("{host} says it is another authorization server, so rein does not sign in there")
    } else {
        format!(
            "{host} offers no sign-in that rein can use. If the server takes a token, add it as \
             an Authorization header"
        )
    }))
}

fn parse_authorization_server(
    issuer: &str,
    document: &serde_json::Map<String, Value>,
    reach: Reach,
) -> Result<AuthorizationServer, SignInError> {
    let endpoint = |name: &str| {
        document
            .get(name)
            .and_then(Value::as_str)
            .map(|text| checked_url(text, reach))
            .transpose()
    };
    let missing =
        |what: &str| SignInError::new(format!("the authorization server names no {what}"));
    // The specification has the client refuse a server that does not say it
    // checks S256: without it a stolen code would be enough.
    if !strings(document.get("code_challenge_methods_supported"))
        .is_some_and(|methods| methods.contains(&"S256"))
    {
        return Err(SignInError::new(
            "the authorization server does not support PKCE with S256, which signing in needs",
        ));
    }
    let methods = strings(document.get("token_endpoint_auth_methods_supported"));
    let takes = |method: &str| {
        methods
            .as_ref()
            .is_none_or(|methods| methods.contains(&method))
    };
    Ok(AuthorizationServer {
        issuer: issuer.to_owned(),
        authorization_endpoint: endpoint("authorization_endpoint")?
            .ok_or_else(|| missing("sign-in page"))?,
        token_endpoint: endpoint("token_endpoint")?.ok_or_else(|| missing("token endpoint"))?,
        registration_endpoint: endpoint("registration_endpoint")?,
        sends_issuer: document
            .get("authorization_response_iss_parameter_supported")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        public_clients: takes("none"),
        secret_in_body: takes("client_secret_post"),
        offline_access: strings(document.get("scopes_supported"))
            .is_some_and(|scopes| scopes.contains(&OFFLINE_ACCESS)),
    })
}

/// How the client proves itself at the token endpoint.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClientAuth {
    /// It has no secret; PKCE protects the code.
    None,
    Basic,
    Post,
}

/// The client an authorization server registered for this sign-in.
#[derive(Clone, Serialize, Deserialize)]
struct Client {
    id: String,
    secret: Option<String>,
    auth: ClientAuth,
}

/// Registers rein with the authorization server (RFC 7591). Each sign-in
/// registers anew, since the redirect address holds that sign-in's port.
async fn register(
    http: &Guarded<'_>,
    server: &AuthorizationServer,
    redirect_uri: &str,
    scopes: Option<&str>,
) -> Result<Client, SignInError> {
    let Some(endpoint) = &server.registration_endpoint else {
        return Err(SignInError::new(
            "the authorization server does not let apps register themselves. Create a token in \
             its settings and add it as an Authorization header",
        ));
    };
    let method = if server.public_clients {
        "none"
    } else if server.secret_in_body {
        "client_secret_post"
    } else {
        "client_secret_basic"
    };
    let mut body = json!({
        "client_name": "rein",
        "application_type": "native",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": method,
    });
    if let Some(scopes) = scopes {
        body["scope"] = Value::String(scopes.to_owned());
    }
    let (status, answer) = answer(
        http.client(endpoint)?.post(endpoint.clone()).json(&body),
        endpoint,
    )
    .await?;
    let refused = || {
        SignInError::new(format!(
            "{} refused to register rein (HTTP {status})",
            host_label(endpoint)
        ))
    };
    let answer = answer.filter(|_| status.is_success()).ok_or_else(refused)?;
    let text = |name: &str| answer.get(name).and_then(Value::as_str);
    let id = text("client_id")
        .filter(|id| !id.is_empty() && id.len() <= MAX_TOKEN_BYTES)
        .ok_or_else(refused)?
        .to_owned();
    let secret = text("client_secret")
        .filter(|secret| !secret.is_empty() && secret.len() <= MAX_TOKEN_BYTES)
        .map(str::to_owned);
    // The server may register another method than the one asked for.
    let auth = match (
        text("token_endpoint_auth_method").unwrap_or(method),
        &secret,
    ) {
        ("none", _) | (_, None) => ClientAuth::None,
        ("client_secret_post", _) => ClientAuth::Post,
        ("client_secret_basic", _) => ClientAuth::Basic,
        _ => {
            return Err(SignInError::new(
                "the authorization server wants a kind of client rein is not",
            ));
        }
    };
    Ok(Client {
        id,
        secret: secret.filter(|_| auth != ClientAuth::None),
        auth,
    })
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

/// A sign-in that worked: the tokens, and all a refresh needs. No `Debug`:
/// nothing may print one.
#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    /// The server URL it was made for. Another URL is another server.
    url: String,
    issuer: String,
    token_endpoint: String,
    /// How near the server was when it named the endpoint above.
    reach: Reach,
    client: Client,
    resource: String,
    scopes: Option<String>,
    access_token: String,
    refresh_token: Option<String>,
    /// Unix seconds: when to refresh, and when the token stops working.
    refresh_at: Option<i64>,
    expires_at: Option<i64>,
}

/// What a token endpoint gave.
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires_in: Option<i64>,
    scopes: Option<String>,
}

/// Why a token endpoint gave none.
#[derive(Debug)]
enum TokenError {
    /// The grant or the client is gone: only a new sign-in helps.
    Rejected(String),
    /// Anything that may pass.
    Failed(String),
}

impl TokenError {
    fn into_message(self) -> String {
        match self {
            Self::Rejected(message) | Self::Failed(message) => message,
        }
    }
}

/// The error codes RFC 6749 defines. Any other text a server sends stays out
/// of messages: it is the server's, and could say anything.
fn known_error(code: &str) -> Option<&'static str> {
    [
        "access_denied",
        "invalid_client",
        "invalid_grant",
        "invalid_request",
        "invalid_scope",
        "invalid_target",
        "server_error",
        "temporarily_unavailable",
        "unauthorized_client",
        "unsupported_grant_type",
        "unsupported_response_type",
    ]
    .into_iter()
    .find(|known| *known == code)
}

/// A token that can go in a header.
fn token_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| {
            !text.is_empty()
                && text.len() <= MAX_TOKEN_BYTES
                && text.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .map(str::to_owned)
}

fn form_body(params: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish()
}

/// Asks `endpoint` for tokens with `params`, as `client`.
async fn request_tokens(
    endpoint: &str,
    reach: Reach,
    client: &Client,
    params: &[(&str, &str)],
) -> Result<Tokens, TokenError> {
    let failed = |error: SignInError| TokenError::Failed(error.to_string());
    let url = checked_url(endpoint, reach).map_err(failed)?;
    let proxies = Proxies::system();
    let http = Guarded {
        reach,
        proxies: &proxies,
    }
    .client(&url)
    .map_err(failed)?;
    let secret = client.secret.as_deref().unwrap_or_default();
    let mut params = params.to_vec();
    let mut request = http
        .post(url.clone())
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    if client.auth == ClientAuth::Basic {
        // RFC 6749 §2.3.1: both halves are form-encoded first.
        let encode =
            |text: &str| form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let pair = STANDARD.encode(format!("{}:{}", encode(&client.id), encode(secret)));
        request = request.header(reqwest::header::AUTHORIZATION, format!("Basic {pair}"));
    } else {
        params.push(("client_id", client.id.as_str()));
        if client.auth == ClientAuth::Post {
            params.push(("client_secret", secret));
        }
    }
    let (status, body) = answer(request.body(form_body(&params)), &url)
        .await
        .map_err(failed)?;
    let body = body.unwrap_or_default();
    if !status.is_success() {
        let code = body
            .get("error")
            .and_then(Value::as_str)
            .and_then(known_error);
        let message = format!(
            "{} refused the sign-in ({})",
            host_label(&url),
            code.map_or_else(|| format!("HTTP {status}"), str::to_owned)
        );
        return Err(match code {
            Some("invalid_grant" | "invalid_client" | "unauthorized_client") => {
                TokenError::Rejected(message)
            }
            _ => TokenError::Failed(message),
        });
    }
    let bearer = body
        .get("token_type")
        .and_then(Value::as_str)
        .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
    let access = token_text(body.get("access_token")).filter(|_| bearer);
    let Some(access) = access else {
        return Err(TokenError::Failed(format!(
            "{} answered without a token rein can use",
            host_label(&url)
        )));
    };
    Ok(Tokens {
        access,
        refresh: token_text(body.get("refresh_token")),
        expires_in: body
            .get("expires_in")
            .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
            .filter(|seconds| *seconds > 0),
        scopes: body.get("scope").and_then(Value::as_str).map(str::to_owned),
    })
}

impl Grant {
    /// The grant with fresh tokens. A server that does not rotate its
    /// refresh token sends none, and the old one stays good.
    fn with(mut self, tokens: Tokens) -> Self {
        let now = Utc::now().timestamp();
        self.access_token = tokens.access;
        if tokens.refresh.is_some() {
            self.refresh_token = tokens.refresh;
        }
        self.expires_at = tokens.expires_in.map(|life| now.saturating_add(life));
        self.refresh_at = tokens
            .expires_in
            .map(|life| now.saturating_add(life - REFRESH_MARGIN.min(life / 2)));
        self
    }

    fn secrets(&self) -> impl Iterator<Item = &String> {
        [
            Some(&self.access_token),
            self.refresh_token.as_ref(),
            self.client.secret.as_ref(),
        ]
        .into_iter()
        .flatten()
    }
}

// ---------------------------------------------------------------------------
// One server's sign-in
// ---------------------------------------------------------------------------

/// A sign-in waiting for the person.
struct Pending {
    state: String,
    verifier: String,
    redirect_uri: String,
    issuer: String,
    sends_issuer: bool,
    token_endpoint: String,
    reach: Reach,
    client: Client,
    resource: String,
    scopes: Option<String>,
    expires_at: Instant,
    /// Closes the loopback listener when the sign-in is over or replaced.
    _listener: DropGuard,
}

#[derive(Default)]
struct Held {
    /// The store was read; until then `grant` says nothing.
    loaded: bool,
    grant: Option<Grant>,
    /// The access token before this grant's. A call sent with it may still
    /// be answered, and the answer may repeat it.
    before: Option<String>,
    /// The grant in memory is newer than the stored one. It must reach the
    /// store before it is used.
    unsaved: bool,
    /// Counts sign-ins, sign-outs and a changed or removed server, so a
    /// refresh or a sign-in that began before one never writes over it.
    generation: u64,
    /// The server refused what rein has, and only the person can help.
    needed: bool,
    /// The scopes a refused call lacked, to ask for at the next sign-in.
    wanted: Option<String>,
    /// No early refresh before this, after one failed.
    retry_at: Option<Instant>,
    pending: Option<Pending>,
}

impl Held {
    /// Nothing is held any more, and nothing that began before may bring it
    /// back.
    fn no_grant(&mut self) {
        if let Some(old) = self.grant.take() {
            self.before = Some(old.access_token);
        }
        self.loaded = true;
        self.unsaved = false;
        self.generation += 1;
    }
}

/// What a request does about its token.
enum Next {
    Use(Option<String>),
    Refresh {
        grant: Box<Grant>,
        generation: u64,
        /// The current token still works if the refresh does not.
        usable: Option<String>,
    },
}

/// The sign-in to one server. Shared by its transport, the hub and the
/// loopback listener, and kept across restarts of the transport, so there is
/// one refresh at a time however many connections come and go.
pub struct ServerAuth {
    /// The server's URL, exactly as configured.
    url: String,
    /// Where the grant is kept, without a part number.
    secret_id: String,
    secrets: Arc<dyn SecretStore>,
    held: Mutex<Held>,
    refreshing: tokio::sync::Mutex<()>,
}

/// What a call that needs the person says, to an agent and on the page.
fn sign_in_needed(detail: &str) -> UpstreamError {
    UpstreamError::SignIn(format!(
        "it needs you to sign in: open Settings → Tools → MCP servers on the computer it \
         runs on{detail}"
    ))
}

/// Someone signed in or out, or changed the server, while a call waited.
fn changed_meanwhile() -> UpstreamError {
    UpstreamError::Unavailable("its sign-in changed during the call; try again".into())
}

impl ServerAuth {
    fn new(server_id: &str, url: &str, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            url: url.to_owned(),
            secret_id: secret_id(server_id, "oauth", "grant"),
            secrets,
            held: Mutex::new(Held::default()),
            refreshing: tokio::sync::Mutex::new(()),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reads the stored grant once. One for another URL is deleted, and so is
    /// what a delete cut short left of one.
    fn load(&self, held: &mut Held) -> Result<(), SecretError> {
        if held.loaded {
            return Ok(());
        }
        let stored = read_parts(&*self.secrets, &self.secret_id)?
            .and_then(|text| serde_json::from_str::<Grant>(&text).ok())
            .filter(|grant| grant.url == self.url);
        if stored.is_none() {
            delete_parts(&*self.secrets, &self.secret_id)?;
        }
        held.grant = stored;
        held.loaded = true;
        Ok(())
    }

    /// Writes the grant in memory to the store, if it is not there yet.
    fn save(&self, held: &mut Held) -> Result<(), SecretError> {
        if held.unsaved
            && let Some(grant) = &held.grant
        {
            write_parts(
                &*self.secrets,
                &self.secret_id,
                &serde_json::to_string(grant)?,
            )?;
        }
        held.unsaved = false;
        Ok(())
    }

    /// Where the sign-in stands, for the server's view and its events.
    pub fn state(&self) -> Option<McpSignInState> {
        let mut held = self.held();
        if let Err(error) = self.load(&mut held) {
            tracing::warn!(%error, "could not read an MCP sign-in");
        }
        if held.needed {
            Some(McpSignInState::Needed)
        } else {
            held.grant.as_ref().map(|_| McpSignInState::SignedIn)
        }
    }

    fn next(&self, refused: Option<&str>) -> Result<Next, UpstreamError> {
        let mut held = self.held();
        let stored = |error: SecretError| {
            UpstreamError::Unavailable(format!("its sign-in could not be read or saved: {error}"))
        };
        self.load(&mut held).map_err(stored)?;
        self.save(&mut held).map_err(stored)?;
        let Some(grant) = &held.grant else {
            return match refused {
                None => Ok(Next::Use(None)),
                Some(_) => Err(sign_in_needed("")),
            };
        };
        let now = Utc::now().timestamp();
        let past = |at: Option<i64>| at.is_some_and(|at| now >= at);
        let dead = past(grant.expires_at) || refused == Some(grant.access_token.as_str());
        let current = grant.access_token.clone();
        if grant.refresh_token.is_none() {
            if dead {
                held.needed = true;
                return Err(sign_in_needed(""));
            }
            return Ok(Next::Use(Some(current)));
        }
        let waits = held.retry_at.is_some_and(|at| Instant::now() < at);
        if !dead && (waits || !past(grant.refresh_at)) {
            return Ok(Next::Use(Some(current)));
        }
        Ok(Next::Refresh {
            grant: Box::new(grant.clone()),
            generation: held.generation,
            usable: (!dead).then_some(current),
        })
    }

    /// The token for the next request to the server, refreshed when it is
    /// about to expire. `refused` is a token the server just answered 401
    /// to, which is never given again. `None`: nobody signed in.
    pub(crate) async fn token(
        self: &Arc<Self>,
        refused: Option<&str>,
    ) -> Result<Option<String>, UpstreamError> {
        if let Next::Use(token) = self.next(refused)? {
            return Ok(token);
        }
        let this = Arc::clone(self);
        let refused = refused.map(str::to_owned);
        // A task of its own: dropping the call that waits here (a Stop, its
        // deadline) must not drop a refresh the server may have answered.
        tokio::spawn(async move { this.refresh(refused.as_deref()).await })
            .await
            .unwrap_or_else(|error| {
                Err(UpstreamError::Transport(format!(
                    "refreshing its sign-in failed: {error}"
                )))
            })
    }

    async fn refresh(&self, refused: Option<&str>) -> Result<Option<String>, UpstreamError> {
        let _one = self.refreshing.lock().await;
        // Whoever held the lock may have done it already.
        let (grant, generation, usable) = match self.next(refused)? {
            Next::Use(token) => return Ok(token),
            Next::Refresh {
                grant,
                generation,
                usable,
            } => (*grant, generation, usable),
        };
        let refresh_token = grant.refresh_token.clone().unwrap_or_default();
        let answer = request_tokens(
            &grant.token_endpoint,
            grant.reach,
            &grant.client,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh_token),
                ("resource", &grant.resource),
            ],
        )
        .await;
        match answer {
            Ok(tokens) => {
                let grant = grant.with(tokens);
                let token = grant.access_token.clone();
                self.adopt(grant, generation, false)?;
                Ok(Some(token))
            }
            Err(TokenError::Rejected(message)) => {
                let mut held = self.held();
                if held.generation != generation {
                    return Err(changed_meanwhile());
                }
                self.drop_grant(&mut held);
                held.needed = true;
                Err(sign_in_needed(&format!(" ({message})")))
            }
            Err(TokenError::Failed(message)) => {
                if usable.is_none() {
                    return Err(UpstreamError::Transport(message));
                }
                self.held().retry_at = Some(Instant::now() + REFRESH_RETRY);
                Ok(usable)
            }
        }
    }

    /// Takes `grant` in place of what is held and saves it. When it cannot be
    /// saved it is kept in memory, and the next request saves it first: the
    /// server may already have retired the tokens before it. A `new` sign-in
    /// also ends any refresh of the one before.
    fn adopt(&self, grant: Grant, generation: u64, new: bool) -> Result<(), UpstreamError> {
        let mut held = self.held();
        if held.generation != generation {
            return Err(changed_meanwhile());
        }
        if new {
            held.generation += 1;
            held.wanted = None;
        }
        if let Some(old) = held.grant.replace(grant) {
            held.before = Some(old.access_token);
        }
        held.loaded = true;
        held.unsaved = true;
        held.needed = false;
        held.retry_at = None;
        self.save(&mut held).map_err(|error| {
            UpstreamError::Unavailable(format!("its sign-in could not be saved: {error}"))
        })
    }

    /// Drops the grant from memory, and from the store as far as that lets
    /// it: for one that is no use to anyone any more.
    fn drop_grant(&self, held: &mut Held) {
        if let Err(error) = delete_parts(&*self.secrets, &self.secret_id) {
            tracing::warn!(%error, "could not delete an MCP sign-in");
        }
        held.no_grant();
    }

    /// Forgets the grant and any sign-in under way, whatever the store says:
    /// this server has no use for it. A refresh or an exchange that is still
    /// running is thrown away when it answers.
    fn forget(&self) {
        let mut held = self.held();
        held.pending = None;
        held.wanted = None;
        self.drop_grant(&mut held);
    }

    /// Deletes the sign-in, the stored one first. When the store refuses,
    /// nothing changed: a sign-in that would be back after a restart must not
    /// look gone now.
    fn delete(&self) -> Result<MutexGuard<'_, Held>, SecretError> {
        let mut held = self.held();
        delete_parts(&*self.secrets, &self.secret_id)?;
        held.pending = None;
        held.wanted = None;
        held.no_grant();
        Ok(held)
    }

    /// Signs out: the person has to sign in again.
    pub fn sign_out(&self) -> Result<(), SignInError> {
        let mut held = self.delete().map_err(|error| {
            SignInError::new(format!(
                "you are still signed in, because the stored sign-in could not be deleted: {error}"
            ))
        })?;
        held.needed = true;
        Ok(())
    }

    /// The error for a request the server refused with `challenge`, after a
    /// refresh was tried. `body` is what the server wrote, already without
    /// the values it was sent (`refusal` in the HTTP transport).
    pub(crate) fn refused(
        &self,
        challenge: &Challenge,
        status: StatusCode,
        body: &str,
    ) -> UpstreamError {
        let mut held = self.held();
        held.needed = true;
        if challenge.scope.is_some() {
            held.wanted.clone_from(&challenge.scope);
        }
        drop(held);
        let colon = if body.is_empty() { "" } else { ": " };
        sign_in_needed(&format!(" (it answered HTTP {status}{colon}{body})"))
    }

    /// The server took a request with the token, so it is good after all. A
    /// scope a call lacked is still missing, and a request that went without
    /// a token says nothing: some servers let anyone list their tools.
    pub(crate) fn accepted(&self) {
        let mut held = self.held();
        if held.needed && held.grant.is_some() && held.wanted.is_none() {
            held.needed = false;
        }
    }

    /// The token held now, without refreshing it: for a goodbye that is not
    /// worth a refresh.
    pub(crate) fn current(&self) -> Option<String> {
        self.held()
            .grant
            .as_ref()
            .map(|grant| grant.access_token.clone())
    }

    /// What must never be in an answer from this server. A value so short
    /// that ordinary words hold it is left out.
    fn own_tokens(&self) -> Vec<String> {
        let held = self.held();
        held.grant
            .iter()
            .flat_map(Grant::secrets)
            .chain(&held.before)
            .filter(|value| value.len() >= MIN_LIVE_LEN)
            .cloned()
            .collect()
    }

    /// `text` without this server's tokens: a server can send back what it
    /// was sent.
    pub(crate) fn scrub(&self, text: &str) -> String {
        redact_values(&self.own_tokens(), text).into_owned()
    }

    /// `error` without this server's tokens and any held 1Password value: a
    /// sign-in's errors name hosts the server chose.
    fn scrub_error(&self, error: SignInError) -> SignInError {
        SignInError::new(self.scrub(&live_values().redact(&error.0)))
    }

    /// [`Self::scrub`] for every string in `value`.
    pub(crate) fn scrub_json(&self, value: &mut Value) {
        let secrets = self.own_tokens();
        if secrets.is_empty() {
            return;
        }
        walk_json(value, &|text: &mut String| {
            if let std::borrow::Cow::Owned(redacted) = redact_values(&secrets, text) {
                *text = redacted;
            }
        });
    }

    // -- signing in ---------------------------------------------------------

    /// Starts a sign-in: finds the authorization server, registers with it
    /// and listens on loopback for the browser. Returns the page to open. A
    /// sign-in started before is over.
    pub async fn begin(
        self: &Arc<Self>,
        name: &str,
        upstreams: &Arc<UpstreamManager>,
    ) -> Result<McpSignIn, SignInError> {
        tokio::time::timeout(BEGIN_TIMEOUT, self.begin_inner(name, upstreams))
            .await
            .unwrap_or_else(|_| {
                Err(SignInError::new(
                    "the server took too long to say where to sign in",
                ))
            })
            .map_err(|error| self.scrub_error(error))
    }

    async fn begin_inner(
        self: &Arc<Self>,
        name: &str,
        upstreams: &Arc<UpstreamManager>,
    ) -> Result<McpSignIn, SignInError> {
        let url = Url::parse(&self.url)
            .map_err(|_| SignInError::new("the server's URL is not a web address"))?;
        // A token over plain http can be read on the way.
        if url.scheme() != "https" && literal_reach(&url) != Ok(Some(Reach::Loopback)) {
            return Err(SignInError::new(
                "signing in needs a server with an https:// URL",
            ));
        }
        let proxies = Proxies::system();
        let (challenge, reach) = probe(&url, &proxies).await?;
        let http = Guarded {
            reach,
            proxies: &proxies,
        };
        let found = discover(&http, &url, &challenge).await?;
        let (generation, wanted, had) = {
            let held = self.held();
            (
                held.generation,
                held.wanted.clone(),
                held.grant.as_ref().and_then(|grant| grant.scopes.clone()),
            )
        };
        let challenged = wanted.or(challenge.scope);
        let scopes = match challenged {
            // Scopes granted before stay, or the next call would lack those.
            Some(scopes) => Some(union(&[had.as_deref(), Some(scopes.as_str())])),
            None => found.scopes,
        }
        .map(|scopes| {
            if found.server.offline_access {
                union(&[Some(scopes.as_str()), Some(OFFLINE_ACCESS)])
            } else {
                scopes
            }
        });

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| {
                SignInError::new(format!("could not listen for the browser: {error}"))
            })?;
        let port = listener
            .local_addr()
            .map_err(|error| SignInError::new(format!("could not listen: {error}")))?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let client = register(&http, &found.server, &redirect_uri, scopes.as_deref()).await?;

        let verifier = random_text()?;
        let state = random_text()?;
        let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut params = vec![
            ("response_type", "code"),
            ("client_id", client.id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("state", state.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", found.resource.as_str()),
        ];
        if let Some(scopes) = &scopes {
            params.push(("scope", scopes.as_str()));
        }
        let authorization_url = with_params(&found.server.authorization_endpoint, &params);

        let stop = CancellationToken::new();
        let sign_in = McpSignIn {
            server: name.to_owned(),
            authorization_url,
            host: host_label(&found.server.authorization_endpoint),
            redirect_uri: redirect_uri.clone(),
            expires_at: Utc::now()
                + chrono::Duration::seconds(i64::try_from(SIGN_IN_TTL.as_secs()).unwrap_or(600)),
        };
        {
            let mut held = self.held();
            if held.generation != generation {
                return Err(SignInError::new(
                    "the server was changed or signed out while the sign-in started",
                ));
            }
            held.pending = Some(Pending {
                state,
                verifier,
                redirect_uri,
                issuer: found.server.issuer,
                sends_issuer: found.server.sends_issuer,
                token_endpoint: found.server.token_endpoint.to_string(),
                reach,
                client,
                resource: found.resource,
                scopes,
                expires_at: Instant::now() + SIGN_IN_TTL,
                _listener: stop.clone().drop_guard(),
            });
        }
        listen(
            listener,
            stop,
            Callback {
                auth: Arc::downgrade(self),
                upstreams: Arc::downgrade(upstreams),
            },
        );
        Ok(sign_in)
    }

    /// Finishes the sign-in with the address the browser was sent to: the
    /// loopback listener's request, or what the person pasted from a browser
    /// on another device. On success the server is started again.
    pub async fn finish(
        self: &Arc<Self>,
        address: &str,
        upstreams: &Arc<UpstreamManager>,
    ) -> Result<(), SignInError> {
        let (pending, code, generation) = self.take_pending(address)?;
        let this = Arc::clone(self);
        let upstreams = Arc::clone(upstreams);
        // Like a refresh: the code works once, so a client that goes away
        // while it is spent must not lose what it bought.
        tokio::spawn(async move {
            this.exchange(pending, &code, generation).await?;
            tokio::spawn(async move { upstreams.restart_signed(&this).await });
            Ok::<(), SignInError>(())
        })
        .await
        .unwrap_or_else(|error| Err(SignInError::new(format!("the sign-in failed: {error}"))))
        .map_err(|error| self.scrub_error(error))
    }

    /// Checks an answer against the sign-in that waits for one, and takes it.
    /// An answer to another sign-in leaves this one waiting.
    fn take_pending(&self, address: &str) -> Result<(Pending, String, u64), SignInError> {
        let answer = parse_answer(address)?;
        let mut held = self.held();
        let _expired = held
            .pending
            .take_if(|pending| Instant::now() >= pending.expires_at);
        let Some(pending) = held
            .pending
            .take_if(|pending| answer.state.as_deref() == Some(pending.state.as_str()))
        else {
            return Err(SignInError::new(if held.pending.is_some() {
                "that address belongs to another sign-in. Copy the one your browser shows now"
            } else {
                "no sign-in is waiting for this server any more. Start it again"
            }));
        };
        let generation = held.generation;
        drop(held);
        // RFC 9207: before the code is sent anywhere, and before anything
        // else in the answer is believed, its error included.
        let from_issuer = match &answer.issuer {
            Some(issuer) => *issuer == pending.issuer,
            None => !pending.sends_issuer,
        };
        if !from_issuer {
            return Err(SignInError::new(
                "the answer did not come from the server you signed in to. Start again",
            ));
        }
        if let Some(error) = &answer.error {
            return Err(SignInError::new(match known_error(error) {
                Some("access_denied") => "the sign-in was declined".to_owned(),
                Some(code) => format!("the sign-in was refused ({code})"),
                None => "the sign-in was refused".to_owned(),
            }));
        }
        let code = answer
            .code
            .ok_or_else(|| SignInError::new("that address has no sign-in code in it"))?;
        Ok((pending, code, generation))
    }

    async fn exchange(
        &self,
        pending: Pending,
        code: &str,
        generation: u64,
    ) -> Result<(), SignInError> {
        let tokens = request_tokens(
            &pending.token_endpoint,
            pending.reach,
            &pending.client,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &pending.redirect_uri),
                ("code_verifier", &pending.verifier),
                ("resource", &pending.resource),
            ],
        )
        .await
        .map_err(|error| SignInError::new(error.into_message()))?;
        // What was asked for, with what was given: a later step-up asks for
        // both again.
        let scopes = [pending.scopes.as_deref(), tokens.scopes.as_deref()];
        let scopes = Some(union(&scopes)).filter(|scopes| !scopes.is_empty());
        let grant = Grant {
            url: self.url.clone(),
            issuer: pending.issuer,
            token_endpoint: pending.token_endpoint,
            reach: pending.reach,
            client: pending.client,
            resource: pending.resource,
            scopes,
            access_token: String::new(),
            refresh_token: None,
            refresh_at: None,
            expires_at: None,
        }
        .with(tokens);
        self.adopt(grant, generation, true)
            .map_err(|error| SignInError::new(error.to_string()))
    }
}

/// Asks the server for its challenge the way an MCP client without a token
/// does, and notes how near the address is that answered. The configured
/// headers are not sent: they may be meant to replace a sign-in.
///
/// Behind a proxy the address that answered is the proxy's, often on this
/// computer. It says nothing about the server, whatever the server's name
/// leads to, so a server with a name then counts as being on the internet.
async fn probe(url: &Url, proxies: &Proxies) -> Result<(Challenge, Reach), SignInError> {
    let client = proxies.client(http_client_builder(), url)?;
    let body = crate::jsonrpc::request(1, "initialize", crate::upstream::initialize_params());
    let response = client
        .post(url.clone())
        .header(ACCEPT, "application/json, text/event-stream")
        .timeout(REQUEST_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            SignInError::new(format!(
                "{} could not be reached: {}",
                host_label(url),
                describe(error)
            ))
        })?;
    let reach = match literal_reach(url) {
        Ok(Some(near)) => near,
        _ if proxies.carrying(url).is_some() => Reach::Public,
        _ => response
            .remote_addr()
            .and_then(|address| reach_of(address.ip()))
            .unwrap_or(Reach::Public),
    };
    Ok((challenge(&response).unwrap_or_default(), reach))
}

/// Every scope in `lists`, once each, in order.
fn union(lists: &[Option<&str>]) -> String {
    let mut scopes: Vec<&str> = Vec::new();
    for scope in lists
        .iter()
        .flatten()
        .flat_map(|list| list.split_whitespace())
    {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    scopes.join(" ")
}

/// 32 random bytes as text: a PKCE verifier, or a `state`.
fn random_text() -> Result<String, SignInError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| SignInError::new("this computer gave no random numbers"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// `endpoint` with `params`, which replace any of the same name it had.
fn with_params(endpoint: &Url, params: &[(&str, &str)]) -> String {
    let kept: Vec<(String, String)> = endpoint
        .query_pairs()
        .filter(|(name, _)| !params.iter().any(|(own, _)| own == name))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let mut url = endpoint.clone();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(kept)
        .extend_pairs(params);
    url.to_string()
}

/// What an authorization server sent back through the browser.
#[derive(Debug, Default)]
struct Answer {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    issuer: Option<String>,
}

/// Reads the address a browser was sent to. Browsers hide `http://` when an
/// address is copied by hand, so it may be missing.
fn parse_answer(address: &str) -> Result<Answer, SignInError> {
    let address = address.trim();
    let unreadable = || {
        SignInError::new(
            "that is not the address of the page your browser ended on. Copy all of it",
        )
    };
    let url = Url::parse(address)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .or_else(|| Url::parse(&format!("http://{address}")).ok())
        .ok_or_else(unreadable)?;
    let mut answer = Answer::default();
    for (name, value) in url.query_pairs() {
        let slot = match name.as_ref() {
            "state" => &mut answer.state,
            "code" => &mut answer.code,
            "error" => &mut answer.error,
            "iss" => &mut answer.issuer,
            _ => continue,
        };
        // RFC 6749 §3.1: a parameter appears once, or the answer is not one.
        if slot.replace(value.into_owned()).is_some() {
            return Err(unreadable());
        }
    }
    if answer.state.is_none() {
        return Err(unreadable());
    }
    Ok(answer)
}

// ---------------------------------------------------------------------------
// The loopback listener
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Callback {
    auth: Weak<ServerAuth>,
    upstreams: Weak<UpstreamManager>,
}

/// Serves the redirect address until the sign-in is over.
fn listen(listener: tokio::net::TcpListener, stop: CancellationToken, callback: Callback) {
    let app = axum::Router::new()
        .route("/callback", axum::routing::get(receive))
        .with_state(callback);
    tokio::spawn(async move {
        let serve = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned());
        let _ = tokio::time::timeout(SIGN_IN_TTL, async move { serve.await }).await;
    });
}

async fn receive(State(callback): State<Callback>, uri: Uri) -> Response {
    let (Some(auth), Some(upstreams)) = (callback.auth.upgrade(), callback.upstreams.upgrade())
    else {
        return page(
            StatusCode::GONE,
            "This sign-in is over. Start it again in rein.",
        );
    };
    let query = uri.query().unwrap_or_default();
    match auth
        .finish(&format!("http://127.0.0.1/callback?{query}"), &upstreams)
        .await
    {
        Ok(()) => page(
            StatusCode::OK,
            "You are signed in. You can close this page and go back to rein.",
        ),
        Err(error) => page(
            StatusCode::BAD_REQUEST,
            &format!("rein is not signed in: {error}."),
        ),
    }
}

/// A page with one sentence of rein's own: nothing from the request is in it.
/// The address holds the code, so it is neither cached nor sent on as a
/// referrer.
fn page(status: StatusCode, text: &str) -> Response {
    let text = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    (
        status,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            (
                "content-security-policy",
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
        ],
        format!(
            "<!doctype html><html lang=\"en\"><meta name=\"viewport\" \
             content=\"width=device-width\"><title>rein</title><style>body{{font:16px/1.5 \
             system-ui;margin:20vh auto;max-width:28rem;padding:0 1rem;color-scheme:light \
             dark}}</style><p>{text}</p></html>"
        ),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// The parts a stored value is in: the entry at `id` names a set of them.
fn part_ids(store: &dyn SecretStore, id: &str) -> Result<Vec<String>, SecretError> {
    let Some(head) = store.get(id)? else {
        return Ok(Vec::new());
    };
    let Some((set, count)) = head
        .split_once(':')
        .and_then(|(set, count)| Some((set, count.parse::<usize>().ok()?)))
    else {
        return Ok(Vec::new());
    };
    Ok((0..count)
        .map(|part| format!("{id}/{set}/{part}"))
        .collect())
}

fn read_parts(store: &dyn SecretStore, id: &str) -> Result<Option<String>, SecretError> {
    let parts = part_ids(store, id)?;
    let mut text = String::new();
    for part in &parts {
        match store.get(part)? {
            Some(value) => text.push_str(&value),
            None => return Ok(None),
        }
    }
    Ok(Some(text).filter(|text| !text.is_empty()))
}

/// Stores `text` as a new set of parts and then points `id` at it, so a
/// store that fails half way still has the value from before.
fn write_parts(store: &dyn SecretStore, id: &str, text: &str) -> Result<(), SecretError> {
    let before = part_ids(store, id)?;
    let set = uuid::Uuid::now_v7().simple().to_string();
    let characters: Vec<char> = text.chars().collect();
    let parts: Vec<String> = characters
        .chunks(STORE_PART_CHARS)
        .map(|part| part.iter().collect())
        .collect();
    let ids: Vec<String> = (0..parts.len())
        .map(|part| format!("{id}/{set}/{part}"))
        .collect();
    let written = ids
        .iter()
        .zip(&parts)
        .try_for_each(|(id, part)| store.put(id, part))
        .and_then(|()| store.put(id, &format!("{set}:{}", parts.len())));
    let stale = if written.is_ok() { &before } else { &ids };
    for id in stale {
        let _ = store.delete(id);
    }
    written
}

/// Deletes the parts, and last the entry that names them: a store that fails
/// half way still says what is left to delete.
fn delete_parts(store: &dyn SecretStore, id: &str) -> Result<(), SecretError> {
    if store.get(id)?.is_none() {
        return Ok(());
    }
    for part in &part_ids(store, id)? {
        store.delete(part)?;
    }
    store.delete(id)
}

// ---------------------------------------------------------------------------
// Every server's sign-in
// ---------------------------------------------------------------------------

/// The sign-ins of this computer's servers, by server id. They do not sync:
/// refresh tokens rotate, so two computers would sign each other out.
pub struct SignIns {
    secrets: Arc<dyn SecretStore>,
    servers: Mutex<BTreeMap<String, Arc<ServerAuth>>>,
}

impl SignIns {
    /// Creates the set over the hub's secret store.
    pub fn new(secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            secrets,
            servers: Mutex::new(BTreeMap::new()),
        }
    }

    fn servers(&self) -> MutexGuard<'_, BTreeMap<String, Arc<ServerAuth>>> {
        self.servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The sign-in of the server `server_id`, for its transport. `url` is
    /// where the server is now, or `None` when it is one that does not sign
    /// in. Whatever is held for anything else is forgotten: under another
    /// URL it is another server.
    pub fn for_server(&self, server_id: &str, url: Option<&str>) -> Option<Arc<ServerAuth>> {
        let mut servers = self.servers();
        match servers.get(server_id) {
            Some(auth) if Some(auth.url.as_str()) == url => return Some(Arc::clone(auth)),
            Some(auth) => auth.forget(),
            // It may have changed while the daemon was off. One with a URL
            // checks what is stored when it reads it.
            None if url.is_none() => self.unknown(server_id).forget(),
            None => {}
        }
        let Some(url) = url else {
            servers.remove(server_id);
            return None;
        };
        let auth = Arc::new(ServerAuth::new(server_id, url, Arc::clone(&self.secrets)));
        servers.insert(server_id.to_owned(), Arc::clone(&auth));
        Some(auth)
    }

    /// The sign-in of a configured server, when it can have one.
    pub fn get(&self, server_id: &str) -> Option<Arc<ServerAuth>> {
        self.servers().get(server_id).cloned()
    }

    /// Deletes a server's sign-in, the stored one included, before the server
    /// is removed or changed into one the sign-in was not made for. When the
    /// store refuses, the sign-in is as it was, and so must the server be.
    pub fn delete(&self, server_id: &str) -> Result<(), SignInError> {
        self.get(server_id)
            .unwrap_or_else(|| self.unknown(server_id))
            .delete()
            .map(drop)
            .map_err(|error| {
                SignInError::new(format!(
                    "nothing was changed, because the server's sign-in could not be deleted: \
                     {error}"
                ))
            })
    }

    /// A stored sign-in nothing is known about but whose it is.
    fn unknown(&self, server_id: &str) -> Arc<ServerAuth> {
        Arc::new(ServerAuth::new(server_id, "", Arc::clone(&self.secrets)))
    }
}

#[cfg(test)]
#[path = "oauth_tests.rs"]
mod tests;
