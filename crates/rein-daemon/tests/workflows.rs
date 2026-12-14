//! Workflows over the daemon's real socket and HTTP listener (ADR-152).

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_harness::FakeHarness;
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, ProtoError, ProtoErrorCode, ResponseBody,
    ServerFrame, WorkflowRequest, WorkflowRunStatus, WorkflowSettings, WorkflowTrigger,
};
use reqwest::StatusCode;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

struct Booted {
    addr: std::net::SocketAddr,
    token: String,
    dir: tempfile::TempDir,
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

async fn boot() -> Booted {
    let dir = tempfile::tempdir().expect("dir");
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Off,
        network_access: None,
        network_port: 0,
    };
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness(std::sync::Arc::new(FakeHarness::new()))
        .build()
        .await
        .expect("build");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    Booted {
        addr,
        token,
        dir,
        shutdown,
        task,
    }
}

struct Socket {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next: u64,
}

impl Socket {
    async fn open(daemon: &Booted) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect");
        let mut socket = Self { ws, next: 1 };
        let hello = socket
            .send(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_workflows"),
                    name: "workflows integration test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        match hello {
            ResponseBody::Hello { workflows, .. } => {
                assert!(workflows, "the daemon speaks workflows")
            }
            other => panic!("unexpected hello: {other:?}"),
        }
        socket
    }

    async fn send(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next;
        self.next += 1;
        let text = serde_json::to_string(&ClientFrame { id, body }).expect("encode");
        self.ws
            .send(Message::Text(text.into()))
            .await
            .expect("send");
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("a reply in time")
                .expect("open")
                .expect("frame");
            let Message::Text(text) = message else {
                continue;
            };
            if let Ok(ServerFrame::Response { id: reply, result }) = serde_json::from_str(&text)
                && reply == id
            {
                return result;
            }
        }
    }

    async fn workflow(&mut self, request: WorkflowRequest) -> Result<ResponseBody, ProtoError> {
        self.send(ClientRequest::Workflow { request }).await
    }
}

#[tokio::test]
async fn a_webhook_starts_a_run_only_while_workflows_are_on() {
    let daemon = boot().await;
    let mut socket = Socket::open(&daemon).await;

    std::fs::write(
        daemon.dir.path().join("workflows").join("hook.toml"),
        "version = 1\n[trigger]\nwebhook = true\n[[steps]]\nkind = \"stop\"\nreason = \"got {{payload.body.action}}\"\n",
    )
    .expect("write definition");

    // Off by default: the folder is readable, nothing can start.
    match socket
        .workflow(WorkflowRequest::GetSettings)
        .await
        .expect("settings")
    {
        ResponseBody::WorkflowSettings { settings } => {
            assert!(!settings.settings.enabled);
            assert!(
                settings.editable && settings.can_run,
                "the local token is the owner"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }
    match socket.workflow(WorkflowRequest::List).await.expect("list") {
        ResponseBody::WorkflowDefinitions { definitions } => {
            assert_eq!(definitions.len(), 1);
            assert!(definitions[0].webhook);
            assert_eq!(definitions[0].error, None);
        }
        other => panic!("unexpected: {other:?}"),
    }
    let refused = socket
        .workflow(WorkflowRequest::Start {
            workflow: "hook".into(),
            payload: Default::default(),
        })
        .await
        .expect_err("off");
    assert_eq!(refused.code, ProtoErrorCode::Unsupported);

    let path = match socket
        .workflow(WorkflowRequest::WebhookUrl {
            workflow: "hook".into(),
        })
        .await
        .expect("path")
    {
        ResponseBody::WorkflowWebhookUrl { path, .. } => path,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(path.starts_with("/webhooks/workflows/"), "{path}");
    let http = reqwest::Client::new();
    let url = format!("http://{}{path}", daemon.addr);
    let off = http
        .post(&url)
        .body(r#"{"action":"opened"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        off.status(),
        StatusCode::NOT_FOUND,
        "a webhook is closed while off"
    );

    socket
        .workflow(WorkflowRequest::SetSettings {
            settings: WorkflowSettings { enabled: true },
        })
        .await
        .expect("turn on");
    let wrong = http
        .post(format!(
            "http://{}/webhooks/workflows/not-a-secret",
            daemon.addr
        ))
        .send()
        .await
        .expect("post");
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    let accepted = http
        .post(&url)
        .body(r#"{"action":"opened"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let runs = match socket
            .workflow(WorkflowRequest::Runs {
                workflow: Some("hook".into()),
                limit: None,
            })
            .await
            .expect("runs")
        {
            ResponseBody::WorkflowRuns { runs } => runs,
            other => panic!("unexpected: {other:?}"),
        };
        if let Some(run) = runs.first()
            && run.status == WorkflowRunStatus::Stopped
        {
            assert_eq!(run.trigger, WorkflowTrigger::Webhook);
            assert_eq!(run.detail.as_deref(), Some("got opened"));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the run finished: {runs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = daemon.shutdown.send(());
    let _ = daemon.task.await;
}
