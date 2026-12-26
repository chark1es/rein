use std::sync::Arc;

use rein_harness::FakeHarness;
use rein_managed_policy::ManagedPolicy;
use rein_protocol::mcp::AgentCapability;
use rein_protocol::{
    AcpAgentSpec, AcpWorkingDir, HarnessKind, HostId, HostUpdateFailure, HostUpdateStage,
    ProtoErrorCode, SelfUpdateMethod, ThreadLifecycleSettings, WorktreeSettings,
};
use serde_json::{Value, json};

use super::{NetworkAccessChoice, network_access, providers, summary, updates};
use crate::acp_agents::AcpAgentService;
use crate::git_settings::GitSettingsStore;
use crate::harnesses::{HarnessCatalog, StaticHarnessCatalog};
use crate::mcp_server::AgentToolSettingsStore;
use crate::thread_lifecycle::ThreadLifecycleSettingsStore;
use crate::worktrees::settings::WorktreeSettingsStore;

fn policy(key: &str, value: Value) -> Arc<ManagedPolicy> {
    let mut document = json!({"schemaVersion": 1, "organization": "Example Corp"});
    document[key] = value;
    Arc::new(ManagedPolicy::parse(document.to_string().as_bytes()).expect("a valid policy"))
}

fn setting(name: &str, value: Value, locked: bool) -> Arc<ManagedPolicy> {
    policy(
        "settings",
        json!({name: {"value": value, "locked": locked}}),
    )
}

#[test]
fn a_locked_worktree_setting_wins_over_the_file_and_comes_back_unlocked() {
    let dir = tempfile::tempdir().unwrap();
    let own = WorktreeSettings {
        branch_prefix: "mine/".into(),
        ..WorktreeSettings::default()
    };
    WorktreeSettingsStore::open(dir.path())
        .unwrap()
        .set(own.clone())
        .unwrap();

    let locked = setting("worktrees.branchPrefix", json!("acme/"), true);
    let store = WorktreeSettingsStore::open_managed(dir.path(), &locked).unwrap();
    assert_eq!(store.get().branch_prefix, "acme/");
    let refused = store.set(own).unwrap_err();
    assert!(refused.contains("Example Corp"), "{refused}");
    assert_eq!(store.get().branch_prefix, "acme/");
    // Another setting still saves, and the lock's value is not written.
    store
        .set(WorktreeSettings {
            location: Some("~/worktrees".into()),
            ..store.get()
        })
        .unwrap();

    let unmanaged = WorktreeSettingsStore::open(dir.path()).unwrap().get();
    assert_eq!(unmanaged.branch_prefix, "mine/");
    assert_eq!(unmanaged.location.as_deref(), Some("~/worktrees"));
}

#[test]
fn locking_the_prefix_suspends_semantic_naming_without_erasing_it() {
    use rein_protocol::{BranchNaming, BranchPrefixStyle};

    let dir = tempfile::tempdir().unwrap();
    let semantic = BranchNaming {
        style: BranchPrefixStyle::Semantic,
        ..BranchNaming::default()
    };
    WorktreeSettingsStore::open(dir.path())
        .unwrap()
        .set(WorktreeSettings {
            naming: Some(semantic.clone()),
            ..WorktreeSettings::default()
        })
        .unwrap();

    let locked = setting("worktrees.branchPrefix", json!("acme/"), true);
    let store = WorktreeSettingsStore::open_managed(dir.path(), &locked).unwrap();
    let mut next = store.get();
    assert_eq!(next.branch_prefix, "acme/");
    assert_eq!(
        next.naming.as_ref().unwrap().style,
        BranchPrefixStyle::Fixed
    );
    next.naming = Some(semantic);
    assert_eq!(
        store.authorize(&next).unwrap_err().code,
        ProtoErrorCode::Forbidden
    );
    assert!(store.set(next).is_err());

    let mut allowed = store.get();
    allowed.naming.as_mut().unwrap().instructions = Some("ticket first".into());
    store.set(allowed).unwrap();
    let restored = WorktreeSettingsStore::open(dir.path())
        .unwrap()
        .get()
        .naming
        .unwrap();
    assert_eq!(restored.style, BranchPrefixStyle::Semantic);
    assert_eq!(restored.instructions.as_deref(), Some("ticket first"));
}

#[test]
fn a_worktree_value_that_cannot_work_stops_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    for (name, value) in [
        ("worktrees.location", "relative/path"),
        ("worktrees.branchPrefix", "bad..prefix"),
    ] {
        let policy = setting(name, json!(value), true);
        assert!(WorktreeSettingsStore::open_managed(dir.path(), &policy).is_err());
    }
}

#[tokio::test]
async fn a_default_holds_until_a_person_chooses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("thread-lifecycle.json");
    let policy = setting("threads.autoSettleAfterDays", json!(30), false);
    let load = || async {
        ThreadLifecycleSettingsStore::load_managed(path.clone(), &policy)
            .await
            .unwrap()
    };
    let store = load().await;
    assert_eq!(store.get().await.auto_settle_after_days, Some(30));
    // Saving something else does not turn the default into their choice.
    store.set_thread_groups(true).await.unwrap();
    let raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(raw.get("auto_settle_after_days").is_none(), "{raw}");

    let chosen = ThreadLifecycleSettings {
        auto_settle_after_days: Some(3),
        ..store.get().await
    };
    store.set(chosen).await.unwrap();
    assert_eq!(load().await.get().await.auto_settle_after_days, Some(3));
}

#[tokio::test]
async fn a_locked_labs_switch_refuses_its_own_request_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("thread-lifecycle.json");
    let policy = setting("threads.moves", json!(false), true);
    let store = ThreadLifecycleSettingsStore::load_managed(path, &policy)
        .await
        .unwrap();
    let refused = store.set_thread_moves(true).await.unwrap_err().into_proto();
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);
    assert_eq!(store.get().await.thread_moves, Some(false));
    store.set_thread_groups(true).await.unwrap();
}

#[test]
fn git_and_agent_tool_switches_hold_to_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let git = setting("git.forkPullRequests", json!(true), true);
    let store = GitSettingsStore::open_managed(dir.path(), &git).unwrap();
    assert!(store.fork_prs());
    assert_eq!(
        store.authorize_fork_prs(false).unwrap_err().code,
        ProtoErrorCode::Forbidden
    );
    assert!(store.set_fork_prs(false).is_err());
    store.set_fork_prs(true).unwrap();
    assert!(!GitSettingsStore::open(dir.path()).fork_prs());

    let host = HostId::new("host_test");
    AgentToolSettingsStore::open(dir.path(), host.clone())
        .set_capability(AgentCapability::ForgeActions, true)
        .unwrap();
    let tools = setting("agentTools.forgeActions", json!(false), true);
    let store = AgentToolSettingsStore::open_managed(dir.path(), host, &tools).unwrap();
    assert_eq!(store.settings().forge_actions, Some(false));
    let refused = store
        .set_capability(AgentCapability::ForgeActions, true)
        .unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(store.settings().forge_actions, Some(false));
    store.set_harness(HarnessKind::Codex, false).unwrap();
}

#[test]
fn a_locked_council_switch_still_lets_a_person_choose_seats() {
    use rein_protocol::{CouncilReviewer, CouncilSettings};

    let dir = tempfile::tempdir().unwrap();
    let host = HostId::new("host_test");
    let council = |enabled| CouncilSettings {
        enabled,
        reviewers: vec![CouncilReviewer::Generator {
            generator_id: "tg_1".into(),
        }],
        ..CouncilSettings::default()
    };
    let open = |locked: bool| {
        let policy = setting("agentTools.councilReview", json!(locked), true);
        AgentToolSettingsStore::open_managed(dir.path(), host.clone(), &policy).unwrap()
    };
    let store = open(false);
    let refused = store.set_council(council(true), true).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    store.set_council(council(false), false).unwrap();
    assert_eq!(store.settings().council, Some(council(false)));

    let store = open(true);
    assert_eq!(store.settings().council, Some(council(true)));
    assert!(store.set_council(council(false), false).is_err());
    store.set_council(council(true), false).unwrap();
    // The administrator's value is not written as the person's.
    let own = AgentToolSettingsStore::open(dir.path(), host.clone());
    assert_eq!(own.settings().council, Some(council(false)));
}

#[test]
fn network_access_follows_the_lock_then_the_person_then_the_default() {
    let choice = |enabled, locked| NetworkAccessChoice { enabled, locked };
    let none = ManagedPolicy::default();
    assert_eq!(network_access(&none, || None), choice(false, false));
    assert_eq!(network_access(&none, || Some(true)), choice(true, false));
    let default = setting("network.access", json!(true), false);
    assert_eq!(network_access(&default, || None), choice(true, false));
    assert_eq!(
        network_access(&default, || Some(false)),
        choice(false, false)
    );
    let locked = setting("network.access", json!(false), true);
    assert_eq!(network_access(&locked, || Some(true)), choice(false, true));
}

#[test]
fn a_flag_cannot_turn_locked_network_access_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config {
        network_access: Some(true),
        extra_bind: Some("0.0.0.0:47801".parse().unwrap()),
        ..crate::config::Config::with_data_dir(dir.path())
    };
    let locked = setting("network.access", json!(false), true);
    assert!(!config.network_access_under(&locked));
    config.apply_listener_policy(&locked).unwrap();
    assert_eq!(config.tailscale, crate::remote::TailscaleMode::Off);
    assert!(config.extra_bind.is_none());
    let local = "[::1]:47801".parse().unwrap();
    config.extra_bind = Some(local);
    config.apply_listener_policy(&locked).unwrap();
    assert_eq!(config.extra_bind, Some(local));
    config.bind = "[::]:47800".parse().unwrap();
    assert!(config.apply_listener_policy(&locked).is_err());
    assert!(!crate::network_access::read_enabled(dir.path()));
}

#[test]
fn only_allowed_drivers_are_in_the_catalog() {
    let catalog: Arc<dyn HarnessCatalog> =
        Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new())));
    let restricted = |allowed: Value| {
        let policy = policy("providers", json!({"allowedDrivers": allowed}));
        providers::check(&policy).unwrap();
        providers::restrict(Arc::clone(&catalog), &policy)
    };
    // The fake harness is Claude Code.
    let no_acp = policy("providers", json!({"allowedDrivers": ["codex"]}));
    assert!(!summary(&no_acp).unwrap().user_agents);
    let denied = restricted(json!(["codex"]));
    assert!(denied.get(HarnessKind::ClaudeCode).is_none());
    assert!(denied.detect(HarnessKind::ClaudeCode).is_none());
    assert!(denied.available().is_empty());
    assert!(
        denied
            .unavailable_reason(HarnessKind::ClaudeCode)
            .contains("administrator")
    );
    assert_eq!(
        denied.unavailable_reason(HarnessKind::Codex),
        catalog.unavailable_reason(HarnessKind::Codex)
    );
    // Denied is not the same as missing: Codex may run, it is only not here.
    assert!(denied.policy_denial(HarnessKind::ClaudeCode).is_some());
    assert_eq!(denied.policy_denial(HarnessKind::Codex), None);
    assert_eq!(catalog.policy_denial(HarnessKind::ClaudeCode), None);
    let allowed = restricted(json!(["claude_code"]));
    assert_eq!(allowed.policy_denial(HarnessKind::ClaudeCode), None);
    assert!(allowed.get(HarnessKind::ClaudeCode).is_some());
    assert_eq!(allowed.available(), vec![HarnessKind::ClaudeCode]);

    let unknown = policy("providers", json!({"allowedDrivers": ["claude"]}));
    assert!(providers::check(&unknown).is_err());
}

/// A pinned program that is never there, so no test starts a real CLI.
fn missing_program() -> &'static str {
    if cfg!(windows) {
        r"C:\rein-test-missing\cli.exe"
    } else {
        "/rein-test-missing/cli"
    }
}

/// The daemon's catalog of built-in adapters under `policy`.
fn builtin_catalog(policy: &Arc<ManagedPolicy>) -> Arc<dyn HarnessCatalog> {
    let mut catalog = StaticHarnessCatalog::new();
    for harness in rein_harness::builtin_adapters_with(&providers::programs(policy).unwrap()) {
        catalog.register(harness);
    }
    providers::restrict(Arc::new(catalog), policy)
}

#[test]
fn a_pinned_program_is_the_only_one_its_driver_runs() {
    let pinned = policy(
        "providers",
        json!({
            "allowedDrivers": ["codex", "claude_code"],
            "drivers": {"codex": {"path": missing_program(), "args": ["-c", "a=b"]}},
        }),
    );
    providers::check(&pinned).unwrap();
    let catalog = builtin_catalog(&pinned);
    let codex = catalog.get(HarnessKind::Codex).unwrap();
    let program = codex.managed_program().expect("pinned");
    assert_eq!(program.path().to_str(), Some(missing_program()));
    // Missing where the administrator said, whatever is on PATH.
    assert_eq!(catalog.detect(HarnessKind::Codex), None);
    // Another allowed driver finds its own, and a pin allows no new one.
    let claude = catalog.get(HarnessKind::ClaudeCode).unwrap();
    assert!(claude.managed_program().is_none());
    assert!(catalog.get(HarnessKind::Opencode).is_none());
    assert!(
        providers::programs(&ManagedPolicy::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_pin_this_build_cannot_run_stops_the_policy_without_naming_a_value() {
    for (driver, name) in [
        ("claude", "ACME"),
        ("claude_code", "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("opencode", "OPENCODE_SERVER_PASSWORD"),
        ("antigravity", "REIN_AGY_PATH"),
    ] {
        let program = json!({"path": missing_program(), "env": {name: "hidden-value"}});
        let policy = policy("providers", json!({"drivers": {driver: program}}));
        let error = format!("{:#}", providers::check(&policy).unwrap_err());
        assert!(error.contains(driver), "{error}");
        assert!(!error.contains("hidden-value"), "{error}");
    }
}

#[tokio::test]
async fn rein_does_not_install_a_pinned_program() {
    use crate::harness_setup::{HarnessSetupService, NoSetupChanged, ProcessSetupRunner};
    let pinned = policy(
        "providers",
        json!({
            "allowedDrivers": ["codex"],
            "drivers": {"codex": {"path": missing_program()}},
        }),
    );
    let setup = Arc::new(HarnessSetupService::new(
        builtin_catalog(&pinned),
        Arc::new(ProcessSetupRunner),
        Arc::new(NoSetupChanged),
    ));
    let client = crate::harness_setup::SetupClient::new();
    let refused = setup
        .start_install(HarnessKind::Codex, &client)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);
    let viewer = crate::harness_setup::SetupViewer {
        client: &client,
        admin: true,
    };
    let listed = setup.list(viewer).await;
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].installed);
    assert_eq!(listed[0].install_command, None);
}

#[tokio::test]
async fn setup_says_a_denied_driver_is_denied_not_missing() {
    use crate::harness_setup::{HarnessSetupService, NoSetupChanged, ProcessSetupRunner};
    let only_codex = policy(
        "providers",
        json!({
            "allowedDrivers": ["codex"],
            "drivers": {"codex": {"path": missing_program()}},
        }),
    );
    let setup = Arc::new(HarnessSetupService::new(
        builtin_catalog(&only_codex),
        Arc::new(ProcessSetupRunner),
        Arc::new(NoSetupChanged),
    ));
    let client = crate::harness_setup::SetupClient::new();
    // Antigravity too: its terminal sign-in is not the advice here.
    for kind in [HarnessKind::ClaudeCode, HarnessKind::Antigravity] {
        for refused in [
            setup.start_install(kind, &client).await.unwrap_err(),
            setup.start_sign_in(kind, true, &client).await.unwrap_err(),
        ] {
            assert_eq!(refused.code, ProtoErrorCode::Forbidden, "{refused:?}");
            assert!(refused.message.contains("administrator"), "{refused:?}");
            let hint = refused.hint.expect("what to do about it");
            assert!(!hint.to_lowercase().contains("install"), "{hint}");
        }
    }
    // Allowed and pinned, but not there: that one is missing.
    let missing = setup
        .start_sign_in(HarnessKind::Codex, true, &client)
        .await
        .unwrap_err();
    assert_eq!(missing.code, ProtoErrorCode::NotFound);
}

#[test]
fn skills_get_the_allowed_drivers_and_the_pinned_paths() {
    let pinned = policy(
        "providers",
        json!({
            "allowedDrivers": ["codex", "claude_code"],
            "drivers": {"codex": {"path": missing_program()}},
        }),
    );
    let access = providers::skill_access(&pinned, &providers::programs(&pinned).unwrap());
    assert_eq!(
        access.allowed,
        Some(vec![HarnessKind::Codex, HarnessKind::ClaudeCode])
    );
    assert_eq!(access.programs.len(), 1);
    assert_eq!(
        access.programs[&HarnessKind::Codex].to_str(),
        Some(missing_program())
    );
    let none = ManagedPolicy::default();
    assert_eq!(
        providers::skill_access(&none, &providers::programs(&none).unwrap()),
        rein_skills::HarnessAccess::default()
    );
}

fn own_agent(id: &str) -> AcpAgentSpec {
    AcpAgentSpec {
        id: id.into(),
        name: "Mine".into(),
        command: "my-agent".into(),
        args: Vec::new(),
        env: Default::default(),
        working_dir: AcpWorkingDir::ThreadWorkspace,
    }
}

#[test]
fn a_managed_agent_replaces_a_persons_and_cannot_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let service = AcpAgentService::open(dir.path()).unwrap();
    service.add(own_agent("review")).unwrap();
    service.add(own_agent("other")).unwrap();

    let instance =
        json!({"driver": "acp", "id": "review", "name": "Review", "command": "review-agent"});
    let managed = policy("providers", json!({"instances": [instance]}));
    let service = AcpAgentService::open_managed(dir.path(), &managed).unwrap();
    assert_eq!(service.spec("review").unwrap().command, "review-agent");
    let edited = service.update("review", own_agent("review")).unwrap_err();
    assert_eq!(edited.code, ProtoErrorCode::Forbidden);
    assert!(service.remove("review").is_err());
    service.remove("other").unwrap();

    // Without the policy the person's own agent is back, and theirs only.
    let service = AcpAgentService::open(dir.path()).unwrap();
    assert_eq!(service.spec("review").unwrap().command, "my-agent");
    assert_eq!(service.list().len(), 1);
}

#[test]
fn a_policy_without_user_agents_leaves_only_the_administrators() {
    let dir = tempfile::tempdir().unwrap();
    AcpAgentService::open(dir.path())
        .unwrap()
        .add(own_agent("mine"))
        .unwrap();
    for providers in [
        json!({"allowUserInstances": false}),
        json!({"allowedDrivers": ["codex"]}),
    ] {
        let service =
            AcpAgentService::open_managed(dir.path(), &policy("providers", providers)).unwrap();
        assert!(service.list().is_empty());
        assert_eq!(
            service.add(own_agent("new")).unwrap_err().code,
            ProtoErrorCode::Forbidden
        );
    }
    assert!(
        AcpAgentService::open(dir.path())
            .unwrap()
            .spec("mine")
            .is_some()
    );
}

#[tokio::test]
async fn updates_off_leaves_nothing_to_check_or_install() {
    let off = policy("updates", json!({"mode": "off"}));
    let refused = updates::check_command(&off).unwrap_err().to_string();
    assert!(refused.contains("Example Corp"), "{refused}");
    let backend = updates::restrict(None, &off);
    assert_eq!(backend.capability().method, SelfUpdateMethod::None);
    assert_eq!(backend.available_version(), None);
    let stage = backend.prepare("req", Arc::new(|_| {})).await;
    assert!(matches!(
        stage,
        HostUpdateStage::Failed {
            failure: HostUpdateFailure::Unavailable { blocked: None },
            ..
        }
    ));

    for mode in ["auto", "manual"] {
        let policy = policy("updates", json!({ "mode": mode }));
        updates::check_command(&policy).unwrap();
    }
    updates::check_command(&ManagedPolicy::default()).unwrap();
}

#[test]
fn a_rollback_to_a_pre_release_is_refused_where_only_stable_is_allowed() {
    let stable = policy("updates", json!({"stableOnly": true}));
    let kept = |version: &'static str| move || Ok(version.to_owned());
    updates::check_rollback(&stable, kept("2.9.0")).unwrap();
    let refused = updates::check_rollback(&stable, kept("2.9.0-rc.1")).unwrap_err();
    assert!(refused.to_string().contains("Example Corp"), "{refused}");
    // A binary that does not say what it is could be one.
    assert!(updates::check_rollback(&stable, || anyhow::bail!("no answer")).is_err());
    // Nothing is run where the policy does not ask.
    updates::check_rollback(&ManagedPolicy::default(), || panic!("not asked")).unwrap();
}

#[test]
fn a_reind_from_another_computer_does_not_get_past_the_feed() {
    let feed = policy(
        "updates",
        json!({"mode": "auto", "feedUrl": "https://updates.example.com/rein"}),
    );
    let refused = updates::check_copied(&feed, "3.0.0").unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("https://updates.example.com/rein"),
        "{refused}"
    );
    updates::check_command(&feed).unwrap();

    let stable = policy("updates", json!({"stableOnly": true}));
    updates::check_copied(&stable, "3.0.0").unwrap();
    assert!(updates::check_copied(&stable, "3.0.0-rc.1").is_err());
    let off = policy("updates", json!({"mode": "off"}));
    assert!(updates::check_copied(&off, "3.0.0").is_err());
    updates::check_copied(&ManagedPolicy::default(), "3.0.0-rc.1").unwrap();
}

#[test]
fn an_unmanaged_computer_says_nothing() {
    assert_eq!(summary(&ManagedPolicy::default()), None);
    let policy = setting("threads.moves", json!(false), true);
    let summary = summary(&policy).unwrap();
    assert_eq!(summary.organization, "Example Corp");
    assert_eq!(summary.locked_settings, vec!["threads.moves".to_owned()]);
    assert!(summary.user_agents);
    assert_eq!(summary.updates, None);
    assert_eq!(summary.managed_feed, None);
    assert_eq!(summary.stable_only, None);
}

#[test]
fn a_summary_explains_the_update_restrictions_without_the_mirror_address() {
    let policy = policy(
        "updates",
        json!({
            "feedUrl": "https://mirror.example.com/internal/releases", "stableOnly": true,
        }),
    );
    let summary = summary(&policy).unwrap();
    assert_eq!(summary.updates, None);
    assert_eq!(summary.managed_feed, Some(true));
    assert_eq!(summary.stable_only, Some(true));
    assert!(
        !serde_json::to_string(&summary)
            .unwrap()
            .contains("mirror.example.com")
    );
}
