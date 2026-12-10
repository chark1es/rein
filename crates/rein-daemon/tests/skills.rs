//! Skills over the daemon's real socket (ADR-130): a test daemon's skill
//! folders live in a sandbox under its data directory, never the real home.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_harness::FakeHarness;
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, HostId, ProtoError, ResponseBody,
    ServerFrame, SkillInventory, SkillPackageTool, SkillSource,
};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

struct SkillsDaemon {
    addr: std::net::SocketAddr,
    token: String,
    host: HostId,
    skills: Arc<rein_skills::SkillsService>,
    dir: tempfile::TempDir,
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl SkillsDaemon {
    /// The sandbox home every builder but `serve` gets.
    fn home(&self) -> PathBuf {
        self.dir.path().join("skills").join("home")
    }

    async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.task.await;
    }
}

async fn boot() -> SkillsDaemon {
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
    // No `with_skills_home`: the default must be the sandbox.
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .build()
        .await
        .expect("build");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let skills = daemon.skills();
    let host = daemon.local_host();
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
    SkillsDaemon {
        addr,
        token,
        host,
        skills,
        dir,
        shutdown,
        task,
    }
}

struct WsClient {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
}

impl WsClient {
    async fn connect(daemon: &SkillsDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect the socket");
        let mut client = Self { ws, next_id: 1 };
        client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_skills"),
                    name: "skills integration test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        client
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        let text = serde_json::to_string(&ClientFrame { id, body }).expect("serialise");
        self.ws
            .send(Message::Text(text.into()))
            .await
            .expect("send frame");
        loop {
            let message = tokio::time::timeout(Duration::from_secs(20), self.ws.next())
                .await
                .expect("timed out waiting for a reply")
                .expect("socket closed")
                .expect("socket error");
            let Message::Text(text) = message else {
                continue;
            };
            let frame: ServerFrame = serde_json::from_str(&text).expect("parse frame");
            if let ServerFrame::Response {
                id: response_id,
                result,
            } = frame
                && response_id == id
            {
                return result;
            }
        }
    }

    async fn inventory(&mut self, host: &HostId) -> SkillInventory {
        match self
            .request(ClientRequest::SkillsList { host: host.clone() })
            .await
            .expect("list skills")
        {
            ResponseBody::Skills { inventory } => inventory,
            other => panic!("unexpected response: {other:?}"),
        }
    }
}

fn write_skill(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).expect("skill folder");
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: About {name}\n---\n\n{body}\n"),
    )
    .expect("SKILL.md");
}

/// What `npx skills add` leaves: the shared folder, Claude Code's link and a
/// lock entry.
fn npx_install(home: &Path, name: &str, body: &str) {
    write_skill(&home.join(".agents/skills").join(name), name, body);
    std::fs::write(
        home.join(".agents/.skill-lock.json"),
        format!(r#"{{"version":3,"skills":{{"{name}":{{"source":"owner/repo"}}}}}}"#),
    )
    .expect("lock");
    std::fs::create_dir_all(home.join(".claude/skills")).expect("claude folder");
    std::os::unix::fs::symlink(
        PathBuf::from("../../.agents/skills").join(name),
        home.join(".claude/skills").join(name),
    )
    .expect("link");
}

#[tokio::test]
async fn a_test_daemon_never_reads_the_real_home() {
    let daemon = boot().await;
    let mut client = WsClient::connect(&daemon).await;
    let inventory = client.inventory(&daemon.host).await;
    let data_dir = daemon.dir.path();
    let shared = inventory.shared_root.clone().expect("a shared folder");
    assert!(Path::new(&shared).starts_with(data_dir), "{shared}");
    assert_eq!(inventory.harnesses.len(), 4);
    for harness in &inventory.harnesses {
        assert!(!harness.reads.is_empty());
        for root in &harness.reads {
            assert!(
                Path::new(root).starts_with(data_dir),
                "{:?} reads {root}, outside the test's data directory",
                harness.harness
            );
        }
    }
    // A scan finds nothing: the real home's skills are not there.
    daemon.skills.rescan().await.expect("scan");
    assert!(client.inventory(&daemon.host).await.skills.is_empty());
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn the_switch_and_a_duplicate_work_over_the_socket() {
    let daemon = boot().await;
    let home = daemon.home();
    npx_install(&home, "unslop", "v2 from npx");
    daemon.skills.rescan().await.expect("scan");
    let mut client = WsClient::connect(&daemon).await;
    let skill = client.inventory(&daemon.host).await.skills[0].clone();
    assert!(
        skill
            .installs
            .iter()
            .all(|state| state.enabled && state.seen == 1)
    );

    for on in [false, true, false, true] {
        let ResponseBody::SkillAdded { skill: after } = client
            .request(ClientRequest::SkillsSetOn {
                host: daemon.host.clone(),
                skill_id: skill.id.clone(),
                on,
            })
            .await
            .expect("set on")
        else {
            panic!("unexpected response");
        };
        for state in &after.installs {
            assert_eq!(state.enabled, on, "{:?}", state.harness);
            assert_eq!(state.seen, u32::from(on), "{:?}", state.harness);
        }
    }
    assert_eq!(
        std::fs::read_link(home.join(".claude/skills/unslop")).expect("the link is back"),
        PathBuf::from("../../.agents/skills/unslop")
    );

    // A hand-made copy in Codex's own folder: Codex now loads it twice.
    write_skill(&home.join(".codex/skills/unslop"), "unslop", "v1 by hand");
    let inventory = client.inventory(&daemon.host).await;
    let duplicate = inventory.duplicates.first().expect("a duplicate");
    assert_eq!(duplicate.name, "unslop");
    let keep = duplicate.places[0].path.clone();
    assert!(keep.ends_with(".agents/skills/unslop"), "{keep}");
    let ResponseBody::Skills { inventory } = client
        .request(ClientRequest::SkillsResolveDuplicate {
            host: daemon.host.clone(),
            name: "unslop".into(),
            keep_path: keep,
        })
        .await
        .expect("resolve the duplicate")
    else {
        panic!("unexpected response");
    };
    assert!(inventory.duplicates.is_empty());
    assert_eq!(
        inventory.disabled.len(),
        1,
        "the hand-made copy is set aside"
    );
    assert!(!home.join(".codex/skills/unslop").exists());
    daemon.stop().await;
}

/// A stand-in for `npx` that lists a package or installs from it the way
/// `npx skills add -g` does.
#[cfg(unix)]
fn fake_npx(dir: &Path) -> PathBuf {
    let script = dir.join("npx");
    std::fs::write(
        &script,
        r#"#!/bin/sh
case " $* " in
  *" --list "*)
    printf '◇  Available Skills\n│\n│    web-design-guidelines\n│\n│      Review UI code.\n│\n└  Done\n'
    exit 0;;
esac
name=web-design-guidelines
mkdir -p "$HOME/.agents/skills/$name"
printf -- '---\nname: %s\ndescription: Review UI code\n---\n\nBody\n' "$name" > "$HOME/.agents/skills/$name/SKILL.md"
printf '{"version":3,"skills":{"%s":{"source":"vercel-labs/agent-skills","skillPath":"skills/%s/SKILL.md"}}}' "$name" "$name" > "$HOME/.agents/.skill-lock.json"
printf '[\n {"name": "%s", "status": "installed", "path": "%s"}\n]\n' "$name" "$HOME/.agents/skills/$name"
"#,
    )
    .expect("script");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

#[cfg(unix)]
#[tokio::test]
async fn package_requests_run_the_skills_cli_from_their_own_task() {
    let daemon = boot().await;
    let bin = tempfile::tempdir().expect("bin");
    daemon.skills.set_npx(Some(fake_npx(bin.path())));
    let mut client = WsClient::connect(&daemon).await;

    let ResponseBody::SkillsPackage { package, skills } = client
        .request(ClientRequest::SkillsListPackage {
            host: daemon.host.clone(),
            package: "vercel-labs/agent-skills".into(),
        })
        .await
        .expect("list the package")
    else {
        panic!("unexpected response");
    };
    assert_eq!(package, "vercel-labs/agent-skills");
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "web-design-guidelines");

    let ResponseBody::SkillsPackageAdded { skills, tool } = client
        .request(ClientRequest::SkillsAddPackage {
            host: daemon.host.clone(),
            package: "vercel-labs/agent-skills".into(),
            skills: vec!["web-design-guidelines".into()],
        })
        .await
        .expect("add the package")
    else {
        panic!("unexpected response");
    };
    assert_eq!(tool, SkillPackageTool::Npx);
    assert!(matches!(skills[0].source, SkillSource::SkillsSh { .. }));
    assert!(
        daemon
            .home()
            .join(".agents/skills/web-design-guidelines")
            .is_dir()
    );
    // Claude Code got rein's link to the shared folder.
    assert!(
        std::fs::symlink_metadata(daemon.home().join(".claude/skills/web-design-guidelines"))
            .expect("a link")
            .file_type()
            .is_symlink()
    );

    // A bad package is refused before anything runs.
    let refused = client
        .request(ClientRequest::SkillsAddPackage {
            host: daemon.host.clone(),
            package: "owner/repo; rm -rf ~".into(),
            skills: Vec::new(),
        })
        .await;
    assert!(refused.is_err());
    daemon.stop().await;
}
