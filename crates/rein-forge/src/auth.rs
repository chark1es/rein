//! Token acquisition for forge accounts.
//!
//! Two paths exist, and both are explicit:
//!
//! - **OAuth device flow** (RFC 8628), implemented for GitHub because it is the
//!   only supported forge that publishes a device authorization grant. The
//!   daemon asks the user to visit a short URL and enter a code; the token is
//!   returned to the daemon and stored in its secret store. GitLab, Gitea and
//!   Forgejo use a personal access token instead (see `docs/forges.md`).
//! - **CLI import** — [`import_gh_token`] and [`import_glab_token`] read an
//!   existing token from the `gh`/`glab` CLIs. They are only called after the
//!   user explicitly chooses "import from CLI"; nothing is imported at startup
//!   and no token is ever logged.
//!
//! This module never persists a token. The daemon owns storage (ADR-016).

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;

use crate::error::{ForgeError, Result};

/// Environment variable that holds a GitHub OAuth app client id.
///
/// The device grant needs a client id, not a secret. Users register an OAuth
/// app (or reuse an existing public app) and set this variable before starting
/// the daemon; `docs/forges.md` explains the required callback-free setup.
pub const GITHUB_CLIENT_ID_ENV: &str = "REIN_GITHUB_CLIENT_ID";

/// Least-privilege scopes requested by the GitHub device flow.
///
/// `repo` is needed for private repositories and review writes; `read:user`
/// resolves the account login. Public-only use could narrow this to
/// `public_repo read:user`, so the daemon lets the caller pass scopes.
pub const GITHUB_DEVICE_SCOPES: &str = "repo read:user";

const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A started device authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceFlowStart {
    /// Opaque code the daemon polls with. Never shown to the user.
    pub device_code: String,
    /// Short code the user types at [`verification_uri`](Self::verification_uri).
    pub user_code: String,
    /// URL the user visits.
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
    /// Minimum seconds between polls.
    pub interval: u64,
}

/// A token obtained from the device flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceToken {
    /// Access token. Callers must hand this straight to the secret store.
    pub access_token: String,
    /// Scopes the forge reports, split on whitespace and commas.
    pub scopes: Vec<String>,
    /// Token type, usually `bearer`.
    pub token_type: String,
}

/// Reads the configured GitHub OAuth app client id.
pub fn github_client_id() -> Option<String> {
    std::env::var(GITHUB_CLIENT_ID_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Starts GitHub's device authorization grant.
pub async fn start_github_device_flow(client_id: &str, scopes: &str) -> Result<DeviceFlowStart> {
    let client_id = client_id.trim();
    if client_id.is_empty() {
        return Err(ForgeError::NotConfigured(format!(
            "no GitHub OAuth client id; set {GITHUB_CLIENT_ID_ENV}"
        )));
    }
    let response = oauth_client()?
        .post(GITHUB_DEVICE_CODE_URL)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form_body(&[("client_id", client_id), ("scope", scopes)]))
        .send()
        .await
        .map_err(|error| ForgeError::Network(error.to_string()))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| ForgeError::Network(error.to_string()))?;
    if !status.is_success() {
        return Err(ForgeError::Http {
            status: status.as_u16(),
            message: oauth_message(&body),
        });
    }
    let value: Value = serde_json::from_str(&body)
        .map_err(|error| ForgeError::Parse(format!("device code response: {error}")))?;
    let device_code = string_field(&value, "device_code")?;
    let user_code = string_field(&value, "user_code")?;
    let verification_uri = value
        .get("verification_uri")
        .and_then(Value::as_str)
        .or_else(|| value.get("verification_url").and_then(Value::as_str))
        .ok_or_else(|| ForgeError::Parse("device code response has no verification URL".into()))?
        .to_owned();
    Ok(DeviceFlowStart {
        device_code,
        user_code,
        verification_uri,
        expires_in: value
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(900),
        interval: value
            .get("interval")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .max(1),
    })
}

/// The result of one device authorization poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevicePoll {
    /// The user has not approved yet.
    Pending {
        /// Seconds the client should wait before polling again.
        interval: u64,
    },
    /// The forge asked the client to slow down.
    SlowDown {
        /// Seconds the client should wait before polling again.
        interval: u64,
    },
    /// The user approved; the account can be stored.
    Authorized(DeviceToken),
    /// The code expired; start a new flow.
    Expired,
    /// The user denied the authorization.
    Denied {
        /// Provider explanation.
        message: String,
    },
}

/// Polls a device authorization exactly once.
///
/// The daemon drives this from the client's poll requests, so it must not
/// sleep. [`poll_github_device_flow`] keeps the blocking convenience for
/// callers without a UI.
pub async fn poll_github_device_once(client_id: &str, device_code: &str) -> Result<DevicePoll> {
    let client_id = client_id.trim();
    if client_id.is_empty() {
        return Err(ForgeError::NotConfigured(format!(
            "no GitHub OAuth client id; set {GITHUB_CLIENT_ID_ENV}"
        )));
    }
    let response = oauth_client()?
        .post(GITHUB_TOKEN_URL)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form_body(&[
            ("client_id", client_id),
            ("device_code", device_code),
            ("grant_type", DEVICE_GRANT_TYPE),
        ]))
        .send()
        .await
        .map_err(|error| ForgeError::Network(error.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| ForgeError::Network(error.to_string()))?;
    if !status.is_success() {
        return Err(ForgeError::Http {
            status: status.as_u16(),
            message: oauth_message(&body),
        });
    }
    let value: Value = serde_json::from_str(&body)
        .map_err(|error| ForgeError::Parse(format!("device token response: {error}")))?;

    if let Some(token) = value.get("access_token").and_then(Value::as_str) {
        if token.trim().is_empty() {
            return Err(ForgeError::Parse(
                "device flow returned an empty token".into(),
            ));
        }
        return Ok(DevicePoll::Authorized(DeviceToken {
            access_token: token.to_owned(),
            scopes: parse_scopes(value.get("scope").and_then(Value::as_str).unwrap_or("")),
            token_type: value
                .get("token_type")
                .and_then(Value::as_str)
                .unwrap_or("bearer")
                .to_owned(),
        }));
    }

    Ok(
        match value.get("error").and_then(Value::as_str).unwrap_or("") {
            "authorization_pending" => DevicePoll::Pending { interval: 5 },
            "slow_down" => DevicePoll::SlowDown { interval: 10 },
            "expired_token" => DevicePoll::Expired,
            "access_denied" => DevicePoll::Denied {
                message: "the device authorization was denied".into(),
            },
            other if !other.is_empty() => DevicePoll::Denied {
                message: oauth_message(&body),
            },
            _ => {
                return Err(ForgeError::Parse(
                    "device token response had no token and no error".into(),
                ));
            }
        },
    )
}

/// Polls until the user approves, denies, or the code expires.
///
/// RFC 8628 error handling is honoured: `authorization_pending` keeps polling,
/// `slow_down` increases the interval by five seconds, and terminal errors are
/// returned as [`ForgeError::Unauthorized`].
pub async fn poll_github_device_flow(
    client_id: &str,
    start: &DeviceFlowStart,
) -> Result<DeviceToken> {
    let deadline = start.expires_in;
    let mut waited = 0u64;
    let mut interval = start.interval;

    loop {
        if waited >= deadline {
            return Err(ForgeError::Unauthorized {
                forge: rein_protocol::ForgeKind::GitHub,
                message: "the device code expired before it was approved".into(),
            });
        }
        sleep(std::time::Duration::from_secs(interval)).await;
        waited = waited.saturating_add(interval);

        match poll_github_device_once(client_id, &start.device_code).await? {
            DevicePoll::Pending { .. } => {}
            DevicePoll::SlowDown { interval: next } => interval = next,
            DevicePoll::Authorized(token) => return Ok(token),
            DevicePoll::Expired => {
                return Err(ForgeError::Unauthorized {
                    forge: rein_protocol::ForgeKind::GitHub,
                    message: "the device code expired; start again".into(),
                });
            }
            DevicePoll::Denied { message } => {
                return Err(ForgeError::Unauthorized {
                    forge: rein_protocol::ForgeKind::GitHub,
                    message,
                });
            }
        }
    }
}

/// How long `gh` or `glab` may take to print a token.
///
/// Either can hang on a keyring unlock (Secret Service, a macOS Keychain
/// prompt nobody sees) or a slow token refresh. The import is the user's own
/// click, so it fails with a clear message instead of holding the request.
pub const CLI_IMPORT_TIMEOUT: Duration = Duration::from_secs(15);

/// Imports a token from the GitHub CLI.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `gh`. `hostname` is a bare host
/// (`ghe.example.com`, never a URL) and selects a GHES host; `None` reads the
/// default host.
pub async fn import_gh_token(hostname: Option<&str>) -> Result<String> {
    let mut args = vec!["auth", "token"];
    if let Some(hostname) = hostname {
        args.extend(["--hostname", hostname]);
    }
    let output = run_cli("gh", &args, CLI_IMPORT_TIMEOUT).await?;
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "gh auth token failed: {}",
            crate::http::redact(String::from_utf8_lossy(&output.stderr).trim())
        )));
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if token.is_empty() {
        return Err(ForgeError::Local(
            "gh is installed but has no token; run `gh auth login`".into(),
        ));
    }
    Ok(token)
}

/// Imports a token from the GitLab CLI.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `glab` (its OAuth tokens expire after about
/// two hours). `hostname` is a bare host and selects a self-hosted GitLab;
/// `None` reads the default host.
pub async fn import_glab_token(hostname: Option<&str>) -> Result<String> {
    let mut args = vec!["auth", "status", "--show-token"];
    if let Some(hostname) = hostname {
        args.extend(["--hostname", hostname]);
    }
    let output = run_cli("glab", &args, CLI_IMPORT_TIMEOUT).await?;
    // `glab auth status` prints to stderr on some versions.
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let token = text
        .lines()
        .filter_map(|line| line.split_once("Token:"))
        .map(|(_, token)| token.trim())
        .find(|token| !token.is_empty() && !token.chars().all(|ch| ch == '*'));
    match token {
        Some(token) => Ok(token.to_owned()),
        None if !output.status.success() => Err(ForgeError::Local(format!(
            "glab auth status failed: {}; run `glab auth login`",
            crate::http::redact(String::from_utf8_lossy(&output.stderr).trim())
        ))),
        None => Err(ForgeError::Local(
            "glab is installed but reported no token; run `glab auth login`".into(),
        )),
    }
}

/// The host a CLI's `--hostname` takes for a forge base URL: the bare host
/// (with a non-default port), or `None` for the CLI's default host.
pub fn cli_hostname(base_url: &str, default_host: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    (!host.eq_ignore_ascii_case(default_host)).then_some(host)
}

/// Runs a credential CLI without a terminal, prompts or colour, and kills it
/// if it has not finished within `timeout`.
///
/// Async, so a CLI waiting on a keyring never blocks a runtime worker.
pub(crate) async fn run_cli(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(ForgeError::Local(format!("run {program}: {error}"))),
        Err(_) => Err(ForgeError::Local(format!(
            "`{program}` did not answer within {} seconds; it may be waiting for a keyring \
             to unlock. Unlock it and try again",
            timeout.as_secs().max(1)
        ))),
    }
}

/// Splits the scopes string from a GitHub token response.
pub fn parse_scopes(value: &str) -> Vec<String> {
    value
        .split([',', ' '])
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn oauth_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("rein-forge/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| ForgeError::Network(error.to_string()))
}

fn string_field(value: &Value, key: &str) -> Result<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| ForgeError::Parse(format!("device code response has no {key}")))
}

fn oauth_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error_description")
                .or_else(|| value.get("error"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_split_on_spaces_and_commas() {
        assert_eq!(
            parse_scopes("repo, read:user  workflow"),
            vec!["repo", "read:user", "workflow"]
        );
        assert!(parse_scopes("").is_empty());
    }

    #[test]
    fn oauth_messages_prefer_the_description() {
        assert_eq!(
            oauth_message(r#"{"error":"bad_verification_code","error_description":"bad code"}"#),
            "bad code"
        );
        assert_eq!(oauth_message("plain text"), "plain text");
    }

    #[test]
    fn cli_hostnames_are_bare_hosts() {
        assert_eq!(cli_hostname("https://github.com", "github.com"), None);
        assert_eq!(
            cli_hostname("https://ghe.example.com", "github.com").as_deref(),
            Some("ghe.example.com")
        );
        assert_eq!(
            cli_hostname("https://gitlab.example.com:8443/", "gitlab.com").as_deref(),
            Some("gitlab.example.com:8443")
        );
        assert_eq!(cli_hostname("https://GitLab.com", "gitlab.com"), None);
    }

    /// A CLI stuck on a keyring prompt fails within the timeout, and the
    /// runtime keeps serving other tasks while it waits.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_cli_times_out_without_blocking_the_runtime() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        let ticks = Arc::new(AtomicU32::new(0));
        let ticker = {
            let ticks = Arc::clone(&ticks);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    ticks.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let started = std::time::Instant::now();
        let error = run_cli("sh", &["-c", "sleep 30"], Duration::from_millis(400))
            .await
            .expect_err("timed out");
        ticker.abort();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(error.to_string().contains("did not answer"), "{error}");
        assert!(ticks.load(Ordering::SeqCst) >= 5, "the runtime was blocked");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_gets_no_stdin_and_no_prompts() {
        let output = run_cli(
            "sh",
            &["-c", "printf '%s' \"$GH_PROMPT_DISABLED\"; cat"],
            Duration::from_secs(5),
        )
        .await
        .expect("ran");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "1");
    }

    #[test]
    fn github_client_id_requires_a_value() {
        // The environment is process-wide; only assert the negative when unset.
        if std::env::var(GITHUB_CLIENT_ID_ENV).is_err() {
            assert!(github_client_id().is_none());
        }
    }
}
