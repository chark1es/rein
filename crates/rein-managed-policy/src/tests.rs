use serde_json::json;

use super::*;

fn policy(value: Value) -> Result<ManagedPolicy, PolicyError> {
    ManagedPolicy::parse(value.to_string().as_bytes())
}

fn with(key: &str, value: Value) -> Result<ManagedPolicy, PolicyError> {
    let mut document = json!({"schemaVersion": 1, "organization": "Example Corp"});
    document[key] = value;
    policy(document)
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

#[test]
fn no_policy_manages_nothing() {
    let policy = ManagedPolicy::default();
    assert!(!policy.is_managed());
    assert!(!policy.manages(Section::Worktrees));
    assert!(policy.allows_driver("codex"));
    assert!(policy.allows_user_instances());
    assert!(policy.allows_updates());
    assert_eq!(policy.background_checks(), None);
    let mut loaded = map(json!({"branch_prefix": "mine/"}));
    policy.apply(Section::Worktrees, &Map::new(), &mut loaded);
    assert_eq!(loaded, map(json!({"branch_prefix": "mine/"})));
}

#[test]
fn a_document_this_build_cannot_enforce_is_refused() {
    assert!(ManagedPolicy::parse(b"").is_err());
    for document in [
        json!({"schemaVersion": 2, "organization": "Example Corp"}),
        json!({"schemaVersion": 1, "organization": " "}),
        json!({"schemaVersion": 1, "organization": "Example Corp", "limits": {}}),
        json!({"schemaVersion": 1, "organization": "Example Corp", "supportUrl": "http://a.example"}),
    ] {
        assert!(policy(document.clone()).is_err(), "{document}");
    }
    for settings in [
        json!({"threads.unknown": {"value": true, "locked": true}}),
        json!({"network.access": {"value": "off", "locked": true}}),
        json!({"network.access": {"value": false}}),
        json!({"network.access": {"locked": true}}),
        json!({"threads.autoSettleAfterDays": {"value": 91, "locked": false}}),
        json!({"worktrees.location": {"value": "", "locked": false}}),
        json!({"worktrees.branchPrefix": {"value": " acme/", "locked": false}}),
    ] {
        assert!(with("settings", settings.clone()).is_err(), "{settings}");
    }
}

#[test]
fn a_default_gives_way_to_a_saved_value_and_a_lock_does_not() {
    let policy = with(
        "settings",
        json!({
            "threads.settleOnMerge": {"value": false, "locked": false},
            "threads.autoSettleAfterDays": {"value": null, "locked": true},
        }),
    )
    .unwrap();
    let built_in = json!({"settle_on_merge": true, "auto_settle_after_days": 7});

    let mut fresh = map(built_in.clone());
    policy.apply(Section::Threads, &Map::new(), &mut fresh);
    assert_eq!(
        fresh,
        map(json!({"settle_on_merge": false, "auto_settle_after_days": null}))
    );

    let saved = map(built_in);
    let mut loaded = saved.clone();
    policy.apply(Section::Threads, &saved, &mut loaded);
    assert_eq!(
        loaded,
        map(json!({"settle_on_merge": true, "auto_settle_after_days": null}))
    );
    assert!(!policy.manages(Section::Git));
}

#[test]
fn only_a_change_to_a_locked_value_is_refused() {
    let policy = with(
        "settings",
        json!({
            "threads.moves": {"value": false, "locked": true},
            "threads.groups": {"value": true, "locked": false},
        }),
    )
    .unwrap();
    let next = |moves, groups| map(json!({"thread_moves": moves, "thread_groups": groups}));
    assert_eq!(policy.refusal(Section::Threads, &next(false, false)), None);
    let refused = policy
        .refusal(Section::Threads, &next(true, true))
        .expect("locked");
    assert!(refused.contains("Example Corp") && refused.contains("threads.moves"));
    assert_eq!(policy.locked_settings(), vec!["threads.moves".to_owned()]);
}

#[test]
fn the_policys_values_never_enter_the_persons_file() {
    let policy = with(
        "settings",
        json!({
            "threads.moves": {"value": false, "locked": true},
            "threads.groups": {"value": true, "locked": false},
        }),
    )
    .unwrap();
    let next = map(json!({"thread_moves": false, "thread_groups": true, "settle_on_merge": true}));
    assert_eq!(
        policy.to_store(Section::Threads, &Map::new(), next.clone()),
        map(json!({"settle_on_merge": true}))
    );
    // What they saved before the lock comes back when it is lifted.
    let stored = map(json!({"thread_moves": true, "thread_groups": true}));
    assert_eq!(
        policy.to_store(Section::Threads, &stored, next),
        map(json!({"thread_moves": true, "thread_groups": true, "settle_on_merge": true}))
    );
    // A choice that differs from a default is theirs.
    let chosen = map(json!({"thread_moves": false, "thread_groups": false}));
    assert_eq!(
        policy.to_store(Section::Threads, &Map::new(), chosen),
        map(json!({"thread_groups": false}))
    );
}

#[test]
fn providers_name_drivers_and_acp_instances() {
    let instance =
        json!({"driver": "acp", "id": "review", "name": "Review", "command": "review-agent"});
    let policy = with(
        "providers",
        json!({
            "allowedDrivers": ["claude_code", "acp"],
            "allowUserInstances": false,
            "instances": [instance],
        }),
    )
    .unwrap();
    assert!(policy.allows_driver("claude_code"));
    assert!(!policy.allows_driver("codex"));
    assert!(!policy.allows_user_instances());
    assert_eq!(policy.instances()[0].id, "review");

    let mut codex = instance.clone();
    codex["driver"] = json!("codex");
    for providers in [
        json!({"allowedDrivers": []}),
        json!({"allowedDrivers": ["codex"], "instances": [instance]}),
        json!({"instances": [codex]}),
        json!({"instances": [instance, instance]}),
    ] {
        assert!(with("providers", providers.clone()).is_err(), "{providers}");
    }
}

/// An absolute path on this platform.
fn program() -> &'static str {
    if cfg!(windows) {
        r"C:\Program Files\Acme\claude.exe"
    } else {
        "/opt/acme/bin/claude"
    }
}

#[test]
fn a_built_in_driver_takes_one_pinned_program() {
    let policy = with(
        "providers",
        json!({
            "allowedDrivers": ["claude_code"],
            "drivers": {"claude_code": {
                "path": program(),
                "args": ["--settings", "$HOME/a b.json"],
                "env": {"ANTHROPIC_BASE_URL": "https://gateway.example"},
            }},
        }),
    )
    .unwrap();
    let drivers: Vec<_> = policy.drivers().collect();
    let [(name, driver)] = drivers.as_slice() else {
        panic!("one driver: {drivers:?}");
    };
    assert_eq!(*name, "claude_code");
    assert_eq!(driver.path, program());
    assert_eq!(driver.args, ["--settings", "$HOME/a b.json"]);
    assert_eq!(driver.env["ANTHROPIC_BASE_URL"], "https://gateway.example");
    let shown = format!("{policy:?}");
    assert!(shown.contains("ANTHROPIC_BASE_URL"), "{shown}");
    assert!(!shown.contains("gateway.example"), "{shown}");
    assert_eq!(ManagedPolicy::default().drivers().count(), 0);

    for providers in [
        json!({"drivers": {"claude_code": {}}}),
        json!({"drivers": {"claude_code": {"path": "claude"}}}),
        json!({"drivers": {"claude_code": {"path": "~/bin/claude"}}}),
        json!({"drivers": {"claude_code": {"path": program(), "shell": true}}}),
        json!({"drivers": {"acp": {"path": program()}}}),
        json!({"allowedDrivers": ["codex"], "drivers": {"claude_code": {"path": program()}}}),
    ] {
        assert!(with("providers", providers.clone()).is_err(), "{providers}");
    }
}

#[test]
fn a_refused_environment_is_named_without_its_value() {
    for env in [
        json!({"GATEWAY": 8_675_309}),
        json!({"GATEWAY": "8675309\0"}),
        json!({"GATEWAY": "op://8675309/item/field"}),
        json!({"A=B": "8675309"}),
        json!("GATEWAY=8675309"),
    ] {
        let driver = json!({"path": program(), "env": env});
        let error = with("providers", json!({"drivers": {"codex": driver}}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("env"), "{error}");
        assert!(!error.contains("8675309"), "{error}");
    }
}

#[test]
fn an_acp_environment_stays_out_of_errors_and_debug_output() {
    let instance = |value| {
        with(
            "providers",
            json!({"instances": [{
                "driver": "acp", "id": "review", "name": "Review", "command": "review",
                "env": { "REVIEW_TOKEN": value }
            }]}),
        )
    };
    let error = instance(json!(8_675_309)).unwrap_err().to_string();
    assert!(error.contains("REVIEW_TOKEN"));
    assert!(!error.contains("8675309"));
    let policy = instance(json!("op://private-vault/review/token")).unwrap();
    let shown = format!("{policy:?}");
    assert!(shown.contains("REVIEW_TOKEN"));
    assert!(!shown.contains("private-vault"));
}

#[test]
fn the_update_mode_holds_the_background_check() {
    let mode = |mode: &str| with("updates", json!({ "mode": mode }));
    assert_eq!(mode("auto").unwrap().background_checks(), Some(true));
    let manual = mode("manual").unwrap();
    assert_eq!(manual.background_checks(), Some(false));
    assert!(manual.allows_updates());
    let off = mode("off").unwrap();
    assert!(!off.allows_updates());
    assert!(off.updates_message().contains("Example Corp"));
    assert!(mode("weekly").is_err());
}
