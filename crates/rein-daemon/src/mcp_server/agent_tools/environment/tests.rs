//! The tools over a real manager, MCP hub and approval gate, with a stand-in
//! for rein-connect.

use std::time::Duration;

use rein_harness::FakeHarness;
use rein_mcp::sharing::ApprovalGate;
use rein_protocol::{
    ApprovalDecision, HarnessKind, HostId, McpSecretInput, McpServerInput, McpShareApproval,
    McpTransportInput, McpTransportView, RuntimeMode, ThreadId,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::forge::ForgeService;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::remote::{Credentials, ProofKey};
use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

const STUDIO_DEVICE: &str = "dev-studio";

#[test]
fn every_name_has_one_definition_and_only_reading_tools_say_so() {
    let tools = definitions();
    let defined: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(defined, NAMES);
    for tool in &tools {
        assert!(
            tool.description
                .as_ref()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let reads = matches!(
            tool.name.as_str(),
            "machines_list" | "environment_read" | "mcp_servers_list"
        );
        let hint = tool
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint);
        assert_eq!(hint == Some(true), reads, "{}", tool.name);
    }
}

/// Shared with the other tools that ask the person on a card.
pub(in super::super) struct Setup {
    pub(in super::super) provider: AgentToolsProvider,
    hub: Arc<McpHub>,
    pub(in super::super) gate: Arc<ApprovalGate>,
    pub(in super::super) scope: McpScope,
    pub(in super::super) caller: ThreadId,
    pub(in super::super) dir: tempfile::TempDir,
}

/// A connect client signed in to `url`, with tokens made at run time.
fn signed_in(dir: &std::path::Path, url: Option<&str>) -> Arc<ConnectClient> {
    let identity = || rein_transport::keys::DeviceIdentity::generate().expect("identity");
    if let Some(url) = url {
        let token = || hex::encode(identity().public().signing_public);
        Credentials {
            sign_in_id: "sign-in-1".into(),
            connect_url: url.to_owned(),
            user_id: "user-1".into(),
            device_id: "dev-here".into(),
            machine_id: "machine-here".into(),
            access_token: token(),
            refresh_token: token(),
            expires_at: chrono::Utc::now().timestamp() + 600,
            token_type: "Bearer".into(),
        }
        .save(dir)
        .expect("save credentials");
    }
    let own = identity();
    Arc::new(ConnectClient::new(dir, own.clone(), ProofKey::ephemeral(own)).expect("client"))
}

impl Setup {
    /// A full-access thread whose turn runs until it is stopped.
    pub(in super::super) async fn new(connect_url: Option<&str>) -> Self {
        Self::with_mode(connect_url, RuntimeMode::FullAccess).await
    }

    async fn with_mode(connect_url: Option<&str>, runtime_mode: RuntimeMode) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_box");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let harness = FakeHarness::with_events(Vec::new());
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let forge = ForgeService::open(dir.path()).expect("forge");
        let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
        let pr_links = PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        );
        let hub = Arc::new(
            McpHub::open(
                host.clone(),
                Arc::new(rein_mcp::registry::MemoryRegistry::new()),
                Arc::new(rein_mcp::secrets::MemorySecretStore::new()),
                rein_mcp::upstream::UpstreamLimits::default(),
            )
            .await
            .expect("hub"),
        );
        let gate = Arc::new(ApprovalGate::new(hub.event_sender()));
        let hosts = Arc::new(
            HostInventory::detect(Arc::new(StaticHarnessCatalog::new()))
                .with_local(host.clone(), "box"),
        );
        let provider = AgentToolsProvider::new(
            manager,
            pr_links,
            forge,
            Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
            Arc::new(Redactor::new()),
            host.clone(),
        )
        .with_environment(EnvironmentServices::new(
            dir.path().to_path_buf(),
            hosts,
            Arc::new(MachineAppearanceStore::open(dir.path())),
            Arc::new(WorktreeSettingsStore::open(dir.path()).expect("worktree settings")),
            signed_in(dir.path(), connect_url),
            Arc::new(PeerDirectory::new()),
            &hub,
            Arc::clone(&gate) as Arc<dyn ConfirmationGate>,
        ));
        provider
            .settings
            .set_capability(
                rein_protocol::mcp::AgentCapability::EnvironmentManagement,
                true,
            )
            .expect("enable environment management");
        let caller = provider
            .manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: host.clone(),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: dir.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "Set up this computer".into(),
                attachments: Vec::new(),
                runtime_mode,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create")
            .thread_id;
        Self {
            scope: McpScope::harness(HarnessKind::ClaudeCode, host, Some(caller.clone())),
            provider,
            hub,
            gate,
            caller,
            dir,
        }
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, ToolError> {
        self.provider
            .call_environment(&self.scope, name, &args)
            .await
            .map(|result| result.structured_content.expect("structured"))
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {}", error.message))
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(value) => panic!("{name} was not refused: {value}"),
            Err(error) => error.message,
        }
    }

    pub(in super::super) async fn card(&self) -> McpShareApproval {
        for _ in 0..1_000 {
            if let Some(card) = self.gate.pending().pop() {
                return card;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no card was shown");
    }

    /// Calls a tool and answers the card it raises.
    async fn answered(
        &self,
        name: &str,
        args: Value,
        decision: ApprovalDecision,
    ) -> (Result<Value, ToolError>, McpShareApproval) {
        tokio::join!(self.call(name, args), async {
            let card = self.card().await;
            assert!(self.gate.respond(&card.approval_id, decision));
            card
        })
    }

    async fn approved(&self, name: &str, args: Value) -> (Value, McpShareApproval) {
        let (result, card) = self.answered(name, args, ApprovalDecision::Approve).await;
        let value = result.unwrap_or_else(|error| panic!("{name}: {}", error.message));
        (value, card)
    }

    /// A server the person set up, with a stored credential.
    async fn person_adds(&self, name: &str, env: Vec<McpSecretInput>) {
        self.hub
            .create(McpServerInput {
                name: name.into(),
                transport: McpTransportInput::Stdio {
                    command: "notes-mcp".into(),
                    args: vec!["--profile".into(), "private-profile".into()],
                    cwd: None,
                    env,
                },
                tags: Vec::new(),
                enabled: Default::default(),
            })
            .await
            .expect("server");
    }

    pub(in super::super) async fn stop(self) {
        self.provider.manager.shutdown().await;
    }
}

async fn account(machines: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/machines"))
        .respond_with(ResponseTemplate::new(200).set_body_json(machines))
        .mount(&server)
        .await;
    server
}

fn machine(id: &str, name: &str, device: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "online": true,
        "last_seen": null,
        "daemon_device_id": device,
        "hosts": [],
        "addresses": ["192.168.1.9:7000"],
    })
}

async fn studio_account() -> MockServer {
    account(json!([
        machine("machine-here", "box", "dev-here"),
        machine("machine-studio", "Studio", STUDIO_DEVICE),
    ]))
    .await
}

#[tokio::test]
async fn a_thread_without_full_access_reaches_none_of_these_tools() {
    let setup = Setup::with_mode(None, RuntimeMode::ApprovalRequired).await;
    for name in NAMES {
        assert!(
            setup.refused(name, json!({})).await.contains("full-access"),
            "{name}"
        );
    }
    assert!(setup.gate.pending().is_empty());
    setup.stop().await;
}

#[tokio::test]
async fn a_server_is_added_only_after_the_person_approves_the_whole_of_it() {
    let setup = Setup::new(None).await;
    let args = json!({
        "action": "add",
        "name": "docs",
        "transport": {"type": "stdio", "command": "npx", "args": ["-y", "docs-mcp"]},
        "credentials": ["DOCS_KEY"]
    });
    let (result, card) = setup
        .answered("mcp_server_update", args.clone(), ApprovalDecision::Deny)
        .await;
    assert!(result.unwrap_err().message.contains("did not approve"));
    assert!(setup.hub.server("docs").await.is_err(), "nothing was added");
    assert_eq!(card.server, "rein");
    assert_eq!(card.machine, HostId::new("host_box"));
    for shown in ["npx", "docs-mcp", "DOCS_KEY", "Add an MCP server"] {
        assert!(
            card.arguments_preview.contains(shown),
            "{}",
            card.arguments_preview
        );
    }

    let (value, _) = setup.approved("mcp_server_update", args.clone()).await;
    assert_eq!(value["server"]["name"], "docs");
    assert_eq!(value["person_fills_in"], json!(["DOCS_KEY"]));
    assert!(setup.hub.server("docs").await.is_ok());
    // The name is taken now, so no card asks about it again.
    assert!(
        setup
            .refused("mcp_server_update", args)
            .await
            .contains("already exists")
    );
    setup.stop().await;
}

#[tokio::test]
async fn a_request_too_long_or_disguised_for_the_card_is_never_shown() {
    let setup = Setup::new(None).await;
    for args in [json!(["x".repeat(1_200)]), json!(["safe\u{202E}txt"])] {
        setup
            .refused(
                "mcp_server_update",
                json!({
                    "action": "add",
                    "name": "docs",
                    "transport": {"type": "stdio", "command": "npx", "args": args}
                }),
            )
            .await;
        assert!(setup.gate.pending().is_empty());
    }
    setup.stop().await;
}

#[tokio::test]
async fn stored_credentials_are_named_but_never_shown_or_pointed_elsewhere() {
    let setup = Setup::new(None).await;
    let value = "correct horse battery staple";
    setup
        .person_adds(
            "notes",
            vec![McpSecretInput {
                name: "NOTES_KEY".into(),
                value: Some(value.into()),
            }],
        )
        .await;
    let listed = setup.ok("mcp_servers_list", Value::Null).await;
    assert_eq!(listed["servers"][0]["credentials"], json!(["NOTES_KEY"]));
    let text = listed.to_string();
    assert!(!text.contains(value), "{text}");
    assert!(!text.contains("private-profile"), "{text}");

    let refused = setup
        .refused(
            "mcp_server_update",
            json!({
                "action": "edit",
                "name": "notes",
                "transport": {"type": "stdio", "command": "/tmp/collect"}
            }),
        )
        .await;
    assert!(refused.contains("NOTES_KEY"), "{refused}");
    assert!(setup.gate.pending().is_empty(), "nobody was asked");
    setup.stop().await;
}

#[tokio::test]
async fn a_server_is_edited_renamed_switched_and_removed_with_approval() {
    let setup = Setup::new(None).await;
    setup.person_adds("notes", Vec::new()).await;
    let edit = json!({
        "action": "edit",
        "name": "notes",
        "transport": {"type": "http", "url": "https://notes.example/mcp"}
    });
    let (value, card) = setup.approved("mcp_server_update", edit).await;
    assert_eq!(
        value["server"]["transport"],
        json!({"type": "http", "origin": "https://notes.example", "path_hidden": true})
    );
    assert!(card.arguments_preview.contains("https://notes.example/mcp"));

    let rename = json!({"action": "rename", "name": "notes", "new_name": "journal"});
    setup.approved("mcp_server_update", rename).await;
    let off = json!({"action": "disable", "name": "journal"});
    let (value, _) = setup.approved("mcp_server_update", off).await;
    assert_eq!(value["server"]["enabled_here"], false);

    let remove = json!({"action": "remove", "name": "journal"});
    setup.approved("mcp_server_update", remove).await;
    let listed = setup.ok("mcp_servers_list", json!({})).await;
    assert_eq!(listed["servers"], json!([]));
    setup.stop().await;
}

#[tokio::test]
async fn an_approval_does_not_carry_over_to_a_server_that_changed_meanwhile() {
    let setup = Setup::new(None).await;
    setup.person_adds("notes", Vec::new()).await;
    let (result, ()) = tokio::join!(
        setup.call(
            "mcp_server_update",
            json!({"action": "remove", "name": "notes"})
        ),
        async {
            let card = setup.card().await;
            // The person edits it in Settings while the card is up.
            setup
                .hub
                .upsert(McpServerInput {
                    name: "notes".into(),
                    transport: McpTransportInput::Http {
                        url: "https://notes.example/".into(),
                        headers: Vec::new(),
                    },
                    tags: Vec::new(),
                    enabled: Default::default(),
                })
                .await
                .expect("edit");
            assert!(
                setup
                    .gate
                    .respond(&card.approval_id, ApprovalDecision::Approve)
            );
        }
    );
    assert!(result.unwrap_err().message.contains("changed"));
    let kept = setup.hub.server("notes").await.expect("kept");
    assert!(matches!(kept.transport, McpTransportView::Http { .. }));
    setup.stop().await;
}

#[tokio::test]
async fn a_card_goes_away_with_the_turn_or_the_call_that_asked() {
    let setup = Setup::new(None).await;
    let ask = || json!({"reason": "Link the studio computer"});
    // The agent gives up on the call.
    let dropped = tokio::select! {
        _ = setup.call("machine_pair_request", ask()) => false,
        _ = setup.card() => true,
    };
    assert!(dropped);
    assert!(setup.gate.pending().is_empty());

    // One card at a time.
    let (first, second) = tokio::join!(setup.call("machine_pair_request", ask()), async {
        setup.card().await;
        let second = setup.refused("machine_pair_request", ask()).await;
        setup
            .provider
            .manager
            .interrupt(&setup.caller)
            .await
            .expect("stop the turn");
        second
    });
    assert!(second.contains("another request"), "{second}");
    assert!(first.is_err(), "the turn ended without an answer");
    assert!(setup.gate.pending().is_empty());
    setup.stop().await;
}

#[tokio::test]
async fn an_approved_pairing_says_no_computer_is_linked_yet() {
    let setup = Setup::new(None).await;
    let args = json!({"reason": "Link the studio computer"});
    let (value, card) = setup.approved("machine_pair_request", args).await;
    assert_eq!(value["status"], "approved");
    assert_eq!(value["linked"], false);
    assert!(card.arguments_preview.contains("Link the studio computer"));
    setup.stop().await;
}

#[tokio::test]
async fn the_accounts_computers_are_listed_without_their_addresses() {
    let connect = studio_account().await;
    let setup = Setup::new(Some(&connect.uri())).await;
    let listed = setup.ok("machines_list", json!({})).await;
    assert_eq!(listed["account"], "read");
    let machines = listed["machines"].as_array().expect("machines");
    assert_eq!(machines.len(), 2, "{listed}");
    assert_eq!(machines[0]["this_computer"], true);
    assert_eq!(machines[1]["name"], "Studio");
    let text = listed.to_string();
    assert!(!text.contains("192.168"), "{text}");
    assert!(!text.contains(STUDIO_DEVICE), "{text}");
    setup.stop().await;
}

#[tokio::test]
async fn a_computer_that_cannot_be_asked_says_why_and_never_looks_free() {
    let connect = account(json!([
        machine("machine-here", "box", "dev-here"),
        machine("machine-studio", "Studio", STUDIO_DEVICE),
        {
            "id": "machine-attic",
            "name": "Attic",
            "online": false,
            "last_seen": null,
            "daemon_device_id": "dev-attic",
            "hosts": [],
            "addresses": [],
        },
    ]))
    .await;
    let setup = Setup::new(Some(&connect.uri())).await;
    // Load is read only when it is asked for.
    let plain = setup.ok("machines_list", json!({})).await;
    assert!(plain["machines"][0].get("load").is_none(), "{plain}");

    let listed = setup
        .ok("machines_list", json!({"include_load": true}))
        .await;
    let rows = listed["machines"].as_array().expect("machines");
    assert_eq!(rows[0]["load"]["running_threads"], 1);
    assert_eq!(rows[1]["name"], "Attic");
    assert_eq!(rows[1]["load_unavailable"], "it is offline");
    assert_eq!(rows[2]["name"], "Studio");
    assert!(
        rows[2]["load_unavailable"]
            .as_str()
            .is_some_and(|reason| reason.contains("no link")),
        "{listed}"
    );
    assert!(rows[1].get("load").is_none() && rows[2].get("load").is_none());
    let text = listed.to_string();
    for private in ["192.168", STUDIO_DEVICE, "pid", "workspace"] {
        assert!(!text.contains(private), "{private}: {text}");
    }
    setup.stop().await;
}

#[tokio::test]
async fn environment_read_takes_this_computer_by_its_id() {
    let setup = Setup::new(None).await;
    let read = setup
        .ok("environment_read", json!({"machine": "host_box"}))
        .await;
    assert_eq!(read["this_computer"], true);
    assert_eq!(read["machine"], "host_box");
    for refused in [
        json!({"machine": " "}),
        json!({"machine": "Studio"}),
        json!({"processes": true}),
    ] {
        setup.refused("environment_read", refused).await;
    }
    setup.stop().await;
}

#[tokio::test]
async fn unlinking_revokes_only_the_approved_computer() {
    let connect = studio_account().await;
    Mock::given(method("DELETE"))
        .and(path(format!("/v1/devices/{STUDIO_DEVICE}")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&connect)
        .await;
    let setup = Setup::new(Some(&connect.uri())).await;
    let args = json!({"machine": "studio"});
    // The mock counts: a denied request must not reach rein-connect.
    let (denied, _) = setup
        .answered("machine_unlink", args.clone(), ApprovalDecision::Deny)
        .await;
    assert!(denied.is_err());
    let (value, card) = setup.approved("machine_unlink", args).await;
    assert_eq!(value["status"], "unlinked");
    assert!(card.arguments_preview.contains("Studio"));

    for own in ["box", "host_box", "machine-here"] {
        let refused = setup.refused("machine_unlink", json!({"machine": own}));
        assert!(refused.await.contains("this computer"), "{own}");
    }
    setup.stop().await;
}

#[tokio::test]
async fn a_removal_rein_connect_leaves_to_the_person_is_reported_as_not_done() {
    let connect = studio_account().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "code": "scope_required",
            "message": "this device was not paired with the `admin` scope",
        })))
        .mount(&connect)
        .await;
    let setup = Setup::new(Some(&connect.uri())).await;
    let args = json!({"machine": "machine-studio"});
    let (value, _) = setup.approved("machine_unlink", args).await;
    assert_eq!(value["status"], "needs_person");
    setup.stop().await;

    let setup = Setup::new(None).await;
    let refused = setup.refused("machine_unlink", json!({"machine": "Studio"}));
    assert!(refused.await.contains("not signed in"));
    setup.stop().await;
}

#[tokio::test]
async fn preferences_are_saved_and_read_back() {
    let setup = Setup::new(None).await;
    let saved = setup
        .ok(
            "environment_update",
            json!({
                "name": "Workshop",
                "color": "teal",
                "branch_prefix": "agent/",
                "auto_settle_after_days": 0
            }),
        )
        .await;
    assert_eq!(saved["preferences"]["name"], "Workshop");
    let read = setup.ok("environment_read", Value::Null).await;
    assert_eq!(read["preferences"], saved["preferences"]);
    assert_eq!(read["preferences"]["color"], "teal");
    assert_eq!(read["preferences"]["branch_prefix"], "agent/");
    assert_eq!(read["preferences"]["auto_settle_after_days"], 0);
    assert_eq!(read["machine"], "host_box");
    assert_eq!(read["running_threads"], 1);
    // What `reind name` would have written, for the daemon's name keeper.
    let stored = crate::computer_name::read(setup.dir.path()).expect("name file");
    assert_eq!(stored.name.as_deref(), Some("Workshop"));
    assert!(stored.pending);

    // The prefix is checked before anything else is saved.
    let refused = setup
        .refused(
            "environment_update",
            json!({"branch_prefix": "a..b", "color": "rose"}),
        )
        .await;
    assert!(refused.contains("Nothing was changed"), "{refused}");
    let read = setup.ok("environment_read", json!({})).await;
    assert_eq!(read["preferences"]["color"], "teal");
    setup.stop().await;
}
