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
//!   existing token from the `gh`/`glab` CLIs, and [`import_cafe_token`] and
//!   [`import_src_token`] do the same for GitCafe's and TanStack Source's.
//!   They are only called after the user explicitly chooses "import from CLI";
//!   nothing is imported at startup and no token is ever logged.
//!
//! Cursor Origin has no importer: its CLI's token works only with a key the
//! CLI keeps, so that client runs the CLI instead.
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

/// Imports a token from the GitHub CLI for one host.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `gh`. `host` comes from [`cli_host`] and is
/// always passed, `github.com` included, so neither `GH_HOST` nor the CLI's
/// own default can pick another instance.
///
/// Nothing `gh` printed reaches an error: a failed `gh` may still print a
/// credential.
pub async fn import_gh_token(host: &str) -> Result<String> {
    import_gh_token_with("gh", host).await
}

pub(crate) async fn import_gh_token_with(program: &str, host: &str) -> Result<String> {
    let output = run_cli(
        program,
        &["auth", "token", "--hostname", host],
        CLI_IMPORT_TIMEOUT,
    )
    .await?;
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "gh could not read a token for {host} ({}); run `gh auth login --hostname {host}`",
            exit_label(&output.status)
        )));
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(ForgeError::Local(format!(
            "gh has no token for {host}; run `gh auth login --hostname {host}`"
        )));
    }
    Ok(token)
}

/// Imports a token from the GitLab CLI for one host.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `glab` (its OAuth tokens expire after about
/// two hours). `host` comes from [`cli_host`] and is always passed,
/// `gitlab.com` included, so neither `GITLAB_HOST` nor the CLI's default can
/// pick another instance.
///
/// A failed `glab auth status` is a failure even when it printed a token
/// (it does when the API check fails), and nothing it printed reaches an
/// error. A host glab reaches over plain `http` is refused.
pub async fn import_glab_token(host: &str) -> Result<String> {
    import_glab_token_with("glab", host).await
}

pub(crate) async fn import_glab_token_with(program: &str, host: &str) -> Result<String> {
    let output = run_cli(
        program,
        &["auth", "status", "--hostname", host, "--show-token"],
        CLI_IMPORT_TIMEOUT,
    )
    .await?;
    let login = || format!("run `glab auth login --hostname {host}`");
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "glab could not confirm its sign-in to {host} ({}); {}",
            exit_label(&output.status),
            login()
        )));
    }
    // Older glab prints `Token: <value>` on stdout; current glab prints
    // `Token found in <source>: <value>` on stderr.
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if glab_uses_plain_http(&text) {
        return Err(ForgeError::Local(format!(
            "glab talks to {host} over plain http; rein imports a CLI token only for https"
        )));
    }
    match glab_token(&text) {
        Some(token) => Ok(token.to_owned()),
        None => Err(ForgeError::Local(format!(
            "glab reported no token for {host}; {}",
            login()
        ))),
    }
}

/// Imports the login the GitCafe CLI stores for one host.
///
/// `cafe` has no command that prints a token for a person. This asks the Git
/// credential helper that `cafe auth http setup` installs, which hands one
/// over in Git's own credential format.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `cafe`. Nothing it printed reaches an error.
pub async fn import_cafe_token(host: &str) -> Result<String> {
    import_cafe_token_with("cafe", host).await
}

pub(crate) async fn import_cafe_token_with(program: &str, host: &str) -> Result<String> {
    let server = format!("https://{host}/api");
    let output = run_cli_with_input(
        program,
        &[
            "auth",
            "http",
            "credential",
            "--host",
            &server,
            "--no-input",
            "get",
        ],
        Some(format!("protocol=https\nhost={host}\n\n")),
        CLI_IMPORT_TIMEOUT,
    )
    .await?;
    let login = format!("run `cafe auth login --host {server}`");
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "cafe could not hand over its login for {host} ({}); {login}",
            exit_label(&output.status)
        )));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("password="))
        .and_then(usable_token)
        .ok_or_else(|| ForgeError::Local(format!("cafe has no login for {host}; {login}")))
}

/// Imports the login the TanStack Source CLI stores for one host.
///
/// Only call this after the user explicitly asks to import, or to refresh an
/// account the user imported from `src`. Nothing it printed reaches an error.
pub async fn import_src_token(host: &str) -> Result<String> {
    import_src_token_with("src", host).await
}

pub(crate) async fn import_src_token_with(program: &str, host: &str) -> Result<String> {
    let output = run_cli(
        program,
        &["auth", "token", "--hostname", host],
        CLI_IMPORT_TIMEOUT,
    )
    .await?;
    let login = format!("run `src auth login --web --hostname {host}`");
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "src could not read a token for {host} ({}); {login}",
            exit_label(&output.status)
        )));
    }
    usable_token(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| ForgeError::Local(format!("src has no token for {host}; {login}")))
}

/// A printed token without the space around it, or `None` when it is empty or
/// is not a single word.
fn usable_token(printed: &str) -> Option<String> {
    let token = printed.trim();
    (!token.is_empty() && !token.chars().any(char::is_whitespace)).then(|| token.to_owned())
}

/// The token in `glab auth status --show-token` output, in either format:
/// `Token: <value>` (older glab) or `Token found in <source>: <value>`
/// (current glab; the source can be a Windows path with its own colon). A
/// masked or empty value is no token.
pub(crate) fn glab_token(text: &str) -> Option<&str> {
    text.lines()
        .map(|line| line.trim_start_matches(|ch: char| !ch.is_ascii_alphanumeric()))
        .filter(|line| line.starts_with("Token:") || line.starts_with("Token found"))
        .filter_map(|line| line.rsplit_once(':').map(|(_, value)| value.trim()))
        .find(|value| {
            !value.is_empty()
                && !value.chars().any(char::is_whitespace)
                && !value.chars().all(|ch| ch == '*')
        })
}

/// Whether glab says it makes API calls for the host over plain `http`
/// (`API calls for <host> are made over http protocol`).
fn glab_uses_plain_http(text: &str) -> bool {
    text.lines().any(|line| {
        line.contains("API calls for")
            && line
                .split_once("made over ")
                .is_some_and(|(_, rest)| rest.trim_start().starts_with("http "))
    })
}

/// How a CLI ended, without anything it printed.
fn exit_label(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => "ended by a signal".into(),
    }
}

/// The host a CLI's `--hostname` takes for an account's base URL: the bare
/// host, with a non-default port.
///
/// It is always passed, the cloud host included. Only an `https` base with no
/// userinfo is accepted: a CLI credential belongs to its host's secure origin,
/// and the CLIs store one token per host whatever the scheme, so an `http`
/// base would send the same credential in the clear.
pub fn cli_host(base_url: &str) -> Result<String> {
    let url = url::Url::parse(base_url.trim())
        .map_err(|_| ForgeError::InvalidRequest("the forge address is not a URL".into()))?;
    if url.scheme() != "https" {
        return Err(ForgeError::InvalidRequest(
            "rein imports a CLI token only for an https forge address; add a token instead".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ForgeError::InvalidRequest(
            "the forge address must not carry a user name or password".into(),
        ));
    }
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| ForgeError::InvalidRequest("the forge address has no host".into()))?
        .to_ascii_lowercase();
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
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
    run_cli_with_input(program, args, None, timeout).await
}

/// [`run_cli`] with something to read on its standard input.
async fn run_cli_with_input(
    program: &str,
    args: &[&str],
    input: Option<String>,
    timeout: Duration,
) -> Result<std::process::Output> {
    use tokio::io::AsyncWriteExt as _;

    let mut command = cli_command(program, args);
    let run = async {
        let Some(input) = input else {
            return command.output().await;
        };
        let mut child = command.stdin(Stdio::piped()).spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // A CLI that already gave up closes its input; its exit says why.
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(ForgeError::Local(format!("run {program}: {error}"))),
        Err(_) => Err(ForgeError::Local(format!(
            "`{program}` did not answer within {} seconds; it may be waiting for a keyring \
             to unlock. Unlock it and try again",
            timeout.as_secs().max(1)
        ))),
    }
}

/// The command [`run_cli`] runs.
fn cli_command(program: &str, args: &[&str]) -> tokio::process::Command {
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
        .env("CAFE_NO_UPDATE_CHECK", "1")
        .env("SRC_NO_TELEMETRY", "1")
        // The host is always named; a default-host variable must not
        // compete with it.
        .env_remove("GH_HOST")
        .env_remove("GITLAB_HOST")
        .env_remove("GL_HOST")
        .env_remove("CAFE_HOST")
        .env_remove("SRC_HOST")
        // These two may be meant for such another host, and would answer in
        // place of the stored login that was asked for.
        .env_remove("CAFE_TOKEN")
        .env_remove("SRC_TOKEN")
        .kill_on_drop(true);
    command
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
    fn cli_hosts_are_always_named_and_only_for_https() {
        assert_eq!(cli_host("https://github.com").unwrap(), "github.com");
        assert_eq!(cli_host("https://GitLab.com/").unwrap(), "gitlab.com");
        assert_eq!(
            cli_host("https://ghe.example.com").unwrap(),
            "ghe.example.com"
        );
        assert_eq!(
            cli_host("https://gitlab.example.com:8443/").unwrap(),
            "gitlab.example.com:8443"
        );
        assert_eq!(cli_host("https://gitlab.com:443").unwrap(), "gitlab.com");
        assert!(cli_host("http://gitlab.example.com").is_err());
        assert!(cli_host("https://user@gitlab.example.com").is_err());
        assert!(cli_host("gitlab.example.com").is_err());
    }

    /// A secret-shaped value built at run time, never a literal.
    fn opaque_secret() -> String {
        format!(
            "{}{}",
            "oa",
            "x".repeat(6) + &std::process::id().to_string() + "Qz9"
        )
    }

    #[test]
    fn glab_tokens_parse_in_both_formats() {
        let secret = opaque_secret();
        let old = format!(
            "gitlab.com\n  \u{2713} Logged in to gitlab.com as alice\n  \u{2713} Token: {secret}\n"
        );
        assert_eq!(glab_token(&old), Some(secret.as_str()));
        let current = format!(
            "gitlab.com\n  \u{2713} API calls for gitlab.com are made over https protocol.\n  \u{2713} Token found in keyring: {secret}\n"
        );
        assert_eq!(glab_token(&current), Some(secret.as_str()));
        let windows = format!("  \u{2713} Token found in C:\\Users\\a\\config.yml: {secret}\n");
        assert_eq!(glab_token(&windows), Some(secret.as_str()));
        assert_eq!(glab_token("  \u{2713} Token: **************\n"), None);
        assert_eq!(glab_token("  x No token found\n"), None);
        assert!(glab_uses_plain_http(
            "  \u{2713} API calls for gitlab.local are made over http protocol."
        ));
        assert!(!glab_uses_plain_http(
            "  \u{2713} API calls for gitlab.com are made over https protocol."
        ));
    }

    /// Writes an executable fake CLI that prints `stdout`/`stderr` and exits
    /// with `code`, recording its arguments.
    #[cfg(unix)]
    fn fake_cli(dir: &std::path::Path, stdout: &str, stderr: &str, code: i32) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(dir.join("out"), stdout).unwrap();
        std::fs::write(dir.join("err"), stderr).unwrap();
        let script = dir.join("cli");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/args'\ncat '{d}/out'\ncat '{d}/err' >&2\nexit {code}\n",
                d = dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.display().to_string()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn glab_import_reads_current_stderr_output_and_names_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let secret = opaque_secret();
        let cli = fake_cli(
            dir.path(),
            "",
            &format!("gitlab.com\n  \u{2713} Token found in keyring: {secret}\n"),
            0,
        );
        let token = import_glab_token_with(&cli, "gitlab.com").await.unwrap();
        assert_eq!(token, secret);
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            ["auth", "status", "--hostname", "gitlab.com", "--show-token"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_cli_never_repeats_what_it_printed() {
        let dir = tempfile::tempdir().unwrap();
        let secret = opaque_secret();
        let printed =
            format!("  x API check failed\n  \u{2713} Token found in keyring: {secret}\n");
        let cli = fake_cli(dir.path(), "", &printed, 1);
        let error = import_glab_token_with(&cli, "gitlab.example.com")
            .await
            .expect_err("a failed glab is a failure");
        assert!(!error.to_string().contains(&secret), "{error}");
        assert!(error.to_string().contains("exit status 1"), "{error}");

        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), &secret, &format!("error near {secret}"), 4);
        let error = import_gh_token_with(&cli, "github.com")
            .await
            .expect_err("a failed gh is a failure");
        assert!(!error.to_string().contains(&secret), "{error}");
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            ["auth", "token", "--hostname", "github.com"]
        );
    }

    #[test]
    fn a_cli_never_sees_a_default_host_variable() {
        let command = cli_command("glab", &["auth", "status"]);
        let removed = command
            .as_std()
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        for name in [
            "GH_HOST",
            "GITLAB_HOST",
            "GL_HOST",
            "CAFE_HOST",
            "CAFE_TOKEN",
            "SRC_HOST",
            "SRC_TOKEN",
        ] {
            assert!(removed.iter().any(|key| key == name), "{name}: {removed:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cafe_and_src_logins_are_read_for_the_named_host() {
        let dir = tempfile::tempdir().unwrap();
        let secret = opaque_secret();
        let cli = fake_cli(
            dir.path(),
            &format!("protocol=https\nhost=git.cafe\nusername=x\npassword={secret}\n"),
            "",
            0,
        );
        let token = import_cafe_token_with(&cli, "git.cafe").await.unwrap();
        assert_eq!(token, secret);
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "auth",
                "http",
                "credential",
                "--host",
                "https://git.cafe/api",
                "--no-input",
                "get"
            ]
        );

        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), &format!("{secret}\n"), "", 0);
        let token = import_src_token_with(&cli, "source.tanstack.com")
            .await
            .unwrap();
        assert_eq!(token, secret);
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            ["auth", "token", "--hostname", "source.tanstack.com"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_signed_out_cafe_or_src_names_the_login_and_nothing_it_printed() {
        let secret = opaque_secret();
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), "", &format!("no login near {secret}"), 1);
        for error in [
            import_cafe_token_with(&cli, "git.cafe").await,
            import_src_token_with(&cli, "source.tanstack.com").await,
        ] {
            let error = error.expect_err("signed out").to_string();
            assert!(!error.contains(&secret), "{error}");
            assert!(error.contains("auth login"), "{error}");
        }
        // Git's format without a password is no login either.
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), "protocol=https\nhost=git.cafe\n", "", 0);
        assert!(import_cafe_token_with(&cli, "git.cafe").await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn glab_over_plain_http_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let secret = opaque_secret();
        let cli = fake_cli(
            dir.path(),
            &format!(
                "  \u{2713} API calls for gitlab.local are made over http protocol.\n  \u{2713} Token: {secret}\n"
            ),
            "",
            0,
        );
        let error = import_glab_token_with(&cli, "gitlab.local")
            .await
            .expect_err("http");
        assert!(!error.to_string().contains(&secret), "{error}");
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
