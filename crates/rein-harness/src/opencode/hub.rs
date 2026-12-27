//! Keeps rein's MCP hub connected in OpenCode.
//!
//! The hub is one runtime MCP server, `rein`, scoped to the workspace. The
//! routes were read in OpenCode's API definitions of 2.2.6, the oldest rein
//! accepts, and 2.6.7, where they are the same:
//!
//! - `PUT /api/experimental/mcp/rein` adds it. The same config again changes
//!   nothing, so a failed server stays failed.
//! - `POST /api/experimental/mcp/rein/connect` stops and starts it, and
//!   answers once that attempt settled. It answers 204 when the server failed
//!   again too: only the list tells.
//! - `GET /api/mcp` lists it as `connected`, `pending`, `failed`,
//!   `needs_auth` or `disabled`.
//!
//! A session start fails when the hub does not connect after one reconnect,
//! and goes on when it is still connecting. Before each prompt the hub is
//! looked at again, since it can be lost without a word: OpenCode drops a
//! workspace that was idle for an hour, and its runtime servers with it, and
//! reports no change. That look never holds a prompt back for long and never
//! refuses it.

use std::time::Duration;

use rein_protocol::HarnessKind;
use serde_json::Value;

use super::{REQUEST_TIMEOUT, ensure_success, mcp_payload};
use crate::{HarnessError, SessionSpec};

const KIND: HarnessKind = HarnessKind::Opencode;
/// The hub's name in OpenCode.
const NAME: &str = "rein";
/// How long a session start waits for a hub that is still connecting.
const SETTLE: Duration = Duration::from_secs(5);
/// How long one status read may take before a prompt.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How long rein waits for a reconnect.
const RECONNECT_WAIT: Duration = Duration::from_secs(10);
/// How long the reconnect's own request lives. Longer than OpenCode tries: a
/// connect cut short left the server pending for good in some versions (t3code
/// saw it in 2.4.0).
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// What OpenCode says about the hub.
#[derive(Debug, PartialEq)]
pub(super) enum HubState {
    Connected,
    /// Still connecting, or not known. OpenCode's own model call waits for a
    /// server that is connecting.
    Settling,
    /// OpenCode does not list it.
    Missing,
    Down {
        message: String,
        /// Whether connecting again can help.
        retry: bool,
    },
}

/// The hub of one session's server.
pub(super) struct Hub {
    http: reqwest::Client,
    base_url: String,
    password: String,
    directory: String,
    /// What adds it. Holds the session's bearer token: never log it.
    payload: Value,
}

impl Hub {
    /// The hub `spec` asks for, if any.
    pub(super) fn new(
        http: &reqwest::Client,
        base_url: &str,
        password: &str,
        spec: &SessionSpec,
    ) -> Option<Self> {
        Some(Self {
            payload: mcp_payload(spec)?,
            http: http.clone(),
            base_url: base_url.to_owned(),
            password: password.to_owned(),
            directory: spec.workspace.to_string_lossy().into_owned(),
        })
    }

    /// Adds the hub to a starting session and waits for it to connect.
    pub(super) async fn open(&self) -> Result<(), HarnessError> {
        let response = self
            .add()
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: KIND,
                message: format!("opencode MCP injection failed: {error}"),
            })?;
        ensure_success(response, "MCP injection", KIND).await?;

        let mut deadline = tokio::time::Instant::now() + SETTLE;
        let mut reconnected = false;
        loop {
            match self.state(REQUEST_TIMEOUT).await? {
                HubState::Connected => return Ok(()),
                HubState::Down { retry: true, .. } if !reconnected => {
                    reconnected = true;
                    self.settle(self.connect()).await;
                    deadline = tokio::time::Instant::now() + SETTLE;
                    continue;
                }
                HubState::Down { message, .. } => {
                    return Err(HarnessError::Protocol {
                        harness: KIND,
                        message: format!("opencode MCP injection failed: {message}"),
                    });
                }
                HubState::Settling | HubState::Missing => {}
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(
                    target: "rein_harness::opencode",
                    "rein MCP server did not report connected before the settle deadline"
                );
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Looks at the hub before a prompt, and brings a lost one back with one
    /// attempt. Only for a session with nothing running: connecting again ends
    /// the calls on the old connection.
    pub(super) async fn check(&self) -> HubState {
        let settled = match self.read().await {
            HubState::Down { retry: true, .. } => self.settle(self.connect()).await,
            HubState::Missing => self.settle(self.add()).await,
            state => return state,
        };
        if !settled {
            return HubState::Settling;
        }
        match self.read().await {
            // OpenCode refused to add it.
            HubState::Missing => HubState::Down {
                message: "OpenCode does not list the rein MCP server".into(),
                retry: true,
            },
            state => state,
        }
    }

    /// [`Self::state`], where a failed read says nothing about the hub.
    async fn read(&self) -> HubState {
        self.state(READ_TIMEOUT).await.unwrap_or_else(|error| {
            tracing::warn!(
                target: "rein_harness::opencode",
                %error,
                "could not read the rein MCP server's status"
            );
            HubState::Settling
        })
    }

    async fn state(&self, timeout: Duration) -> Result<HubState, HarnessError> {
        let response = self
            .request(reqwest::Method::GET, "/api/mcp")
            .timeout(timeout)
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: KIND,
                message: format!("opencode MCP status failed: {error}"),
            })?;
        let response = ensure_success(response, "MCP status", KIND).await?;
        let value: Value = response
            .json()
            .await
            .map_err(|error| HarnessError::Protocol {
                harness: KIND,
                message: format!("opencode MCP status returned invalid JSON: {error}"),
            })?;
        Ok(state_in(&value))
    }

    /// Sends a request that starts the hub and waits up to
    /// [`RECONNECT_WAIT`]. Answers whether that attempt is over. One that takes
    /// longer goes on by itself.
    async fn settle(&self, request: reqwest::RequestBuilder) -> bool {
        let sent = tokio::spawn(request.timeout(RECONNECT_TIMEOUT).send());
        let reason = match tokio::time::timeout(RECONNECT_WAIT, sent).await {
            Ok(Ok(Ok(response))) if response.status().is_success() => return true,
            Ok(Ok(Ok(response))) => response.status().to_string(),
            Ok(Ok(Err(error))) => error.without_url().to_string(),
            Ok(Err(error)) => error.to_string(),
            Err(_) => {
                tracing::warn!(
                    target: "rein_harness::opencode",
                    "the rein MCP server is still reconnecting"
                );
                return false;
            }
        };
        tracing::warn!(
            target: "rein_harness::opencode",
            reason,
            "opencode did not reconnect the rein MCP server"
        );
        true
    }

    fn add(&self) -> reqwest::RequestBuilder {
        self.request(
            reqwest::Method::PUT,
            &format!("/api/experimental/mcp/{NAME}"),
        )
        .json(&self.payload)
    }

    fn connect(&self) -> reqwest::RequestBuilder {
        self.request(
            reqwest::Method::POST,
            &format!("/api/experimental/mcp/{NAME}/connect"),
        )
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base_url))
            .query(&[("location[directory]", self.directory.as_str())])
            .basic_auth("opencode", Some(&self.password))
    }
}

/// The hub's state in an answer of `GET /api/mcp`.
fn state_in(value: &Value) -> HubState {
    let Some(servers) = value["data"].as_array() else {
        return HubState::Settling;
    };
    let Some(server) = servers.iter().find(|server| server["name"] == NAME) else {
        return HubState::Missing;
    };
    let status = &server["status"];
    let down = |retry| HubState::Down {
        message: status["error"]
            .as_str()
            .unwrap_or("the rein MCP hub did not connect")
            .to_owned(),
        retry,
    };
    match status["status"].as_str().unwrap_or_default() {
        "connected" => HubState::Connected,
        "failed" => down(true),
        // The same token would be refused again.
        "needs_auth" => down(false),
        _ => HubState::Settling,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const ADD: &str = "/api/experimental/mcp/rein";
    const CONNECT: &str = "/api/experimental/mcp/rein/connect";

    fn listed(status: &str) -> Value {
        json!({ "data": [
            { "name": "other", "status": { "status": "connected" } },
            { "name": "rein", "status": { "status": status, "error": "no answer" } },
        ] })
    }

    /// A server that answers its status reads with `lists` in order, the last
    /// one from then on.
    async fn server(lists: Vec<Value>) -> MockServer {
        let server = MockServer::start().await;
        for (verb, route) in [("PUT", ADD), ("POST", CONNECT)] {
            Mock::given(method(verb))
                .and(path(route))
                .and(query_param("location[directory]", workspace()))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
        }
        let last = lists.len() - 1;
        for (index, list) in lists.into_iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/api/mcp"))
                .respond_with(ResponseTemplate::new(200).set_body_json(list));
            if index < last {
                mock.up_to_n_times(1).mount(&server).await;
            } else {
                mock.mount(&server).await;
            }
        }
        server
    }

    fn workspace() -> String {
        crate::test_spec().workspace.to_string_lossy().into_owned()
    }

    fn hub(server: &MockServer) -> Hub {
        let mut spec = crate::test_spec();
        spec.mcp_endpoint = Some("http://127.0.0.1:9100/mcp".into());
        Hub::new(&reqwest::Client::new(), &server.uri(), "pw", &spec).expect("a hub")
    }

    async fn asked(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|request| format!("{} {}", request.method, request.url.path()))
            .collect()
    }

    #[tokio::test]
    async fn a_start_reconnects_a_failed_hub_once() {
        let server = server(vec![listed("failed"), listed("connected")]).await;
        hub(&server).open().await.expect("the hub came back");
        assert_eq!(
            asked(&server).await,
            [
                format!("PUT {ADD}"),
                "GET /api/mcp".into(),
                format!("POST {CONNECT}"),
                "GET /api/mcp".into(),
            ]
        );
    }

    #[tokio::test]
    async fn a_start_still_fails_when_the_hub_stays_failed() {
        let server = server(vec![listed("failed")]).await;
        let error = hub(&server).open().await.unwrap_err();
        assert!(
            matches!(&error, HarnessError::Protocol { message, .. } if message.contains("no answer")),
            "{error:?}"
        );
        let connects = asked(&server)
            .await
            .iter()
            .filter(|request| request.contains("/connect"))
            .count();
        assert_eq!(connects, 1, "one attempt, not a loop");
    }

    #[tokio::test]
    async fn a_refused_token_is_not_tried_again() {
        let server = server(vec![listed("needs_auth")]).await;
        assert!(hub(&server).open().await.is_err());
        assert!(!asked(&server).await.contains(&format!("POST {CONNECT}")));
    }

    #[tokio::test]
    async fn a_connected_hub_costs_a_prompt_one_read() {
        let server = server(vec![listed("connected")]).await;
        assert_eq!(hub(&server).check().await, HubState::Connected);
        assert_eq!(asked(&server).await, ["GET /api/mcp"]);
    }

    #[tokio::test]
    async fn a_lost_hub_is_brought_back_before_a_prompt() {
        for (lost, repair) in [
            (listed("failed"), format!("POST {CONNECT}")),
            // OpenCode dropped the idle workspace.
            (json!({ "data": [] }), format!("PUT {ADD}")),
        ] {
            let server = server(vec![lost, listed("connected")]).await;
            assert_eq!(hub(&server).check().await, HubState::Connected);
            assert_eq!(
                asked(&server).await,
                ["GET /api/mcp".to_owned(), repair, "GET /api/mcp".to_owned()]
            );
        }
    }

    #[tokio::test]
    async fn a_hub_that_stays_missing_is_reported_as_lost() {
        let server = server(vec![json!({ "data": [] })]).await;
        assert!(matches!(
            hub(&server).check().await,
            HubState::Down { retry: true, .. }
        ));
        assert_eq!(
            asked(&server).await,
            [
                "GET /api/mcp".to_owned(),
                format!("PUT {ADD}"),
                "GET /api/mcp".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn an_unreadable_status_says_nothing_about_the_hub() {
        let server = MockServer::start().await;
        assert_eq!(hub(&server).check().await, HubState::Settling);
        assert_eq!(asked(&server).await, ["GET /api/mcp"]);
    }
}
