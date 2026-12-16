//! Exercise daemon profile edits in an isolated home.
use std::{fs, path::Path, sync::Arc};

use rein_protocol::{HarnessKind, ProxyProfileDraft, ProxyProfilePatch};
use rein_proxy::{
    DEFAULT_CAPABILITY_TTL, HarnessFiles, MemorySecretStore, ProxyService, harness_kinds,
};
use serde_json::{Value, json};

const CODEX_AUTH: &str = ".codex/auth.json";
const CODEX_CONFIG: &str = ".codex/config.toml";
const CLAUDE: &str = ".claude/settings.json";
const OPEN_AUTH: &str = ".local/share/opencode/auth.json";
const OPEN_CONFIG: &str = ".config/opencode/opencode.json";
const FILES: [&str; 5] = [CODEX_AUTH, CODEX_CONFIG, CLAUDE, OPEN_AUTH, OPEN_CONFIG];

fn open(home: &Path, secrets: &Arc<MemorySecretStore>) -> ProxyService {
    ProxyService::open_with_files(
        home.join("proxy"),
        secrets.clone(),
        DEFAULT_CAPABILITY_TTL,
        HarnessFiles::at(home),
    )
    .unwrap()
}

fn profile(name: &str) -> ProxyProfileDraft {
    ProxyProfileDraft {
        name: name.into(),
        base_url: format!("https://{name}.example/v1"),
        api_key: Some(format!("{name}-{}", std::process::id())),
        management_key: Some(format!("admin-{}", std::process::id())),
        access_keys: vec![],
        default: true,
    }
}

fn write(home: &Path, file: &str, data: &str) {
    let path = home.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn read(home: &Path, file: &str) -> String {
    fs::read_to_string(home.join(file)).unwrap()
}
fn json_file(home: &Path, file: &str) -> Value {
    serde_json::from_str(&read(home, file)).unwrap()
}

fn check(home: &Path, name: &str) {
    let key = profile(name).api_key.unwrap();
    let root = format!("https://{name}.example");
    let auth = json_file(home, CODEX_AUTH);
    assert!(auth["OPENAI_API_KEY"] == key);
    assert_eq!(auth["auth_mode"], "apikey");
    assert!(auth.get("tokens").is_none());
    let config = read(home, CODEX_CONFIG)
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    assert_eq!(config["model_provider"].as_str(), Some("openai"));
    assert_eq!(config["cli_auth_credentials_store"].as_str(), Some("file"));
    assert_eq!(
        config["openai_base_url"].as_str().unwrap(),
        format!("{root}/v1")
    );
    let claude = json_file(home, CLAUDE);
    assert!(claude["env"]["ANTHROPIC_AUTH_TOKEN"] == key);
    assert_eq!(claude["env"]["ANTHROPIC_BASE_URL"], root);
    assert!(claude["env"].get("ANTHROPIC_API_KEY").is_none());
    let auth = json_file(home, OPEN_AUTH);
    assert!(auth["rein-cliproxy"]["key"] == key);
    assert_eq!(auth["rein-cliproxy"]["type"], "api");
    let config = json_file(home, OPEN_CONFIG);
    let settings = &config["providers"]["rein-cliproxy"]["settings"];
    assert!(settings["apiKey"] == key);
    assert_eq!(settings["baseURL"], format!("{root}/v1"));
    for path in FILES.into_iter().chain([
        "proxy/codex-original.json",
        "proxy/claude-code-original.json",
        "proxy/opencode-original.json",
    ]) {
        assert!(!read(home, path).contains(&profile(name).management_key.unwrap()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(home.join(path)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

#[tokio::test]
async fn routing_is_visible_to_tools_outside_rein() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
        assert!(service.override_for(kind, "default").is_some());
    }
    check(home, "local");
    assert!(!home.join(".gemini").exists());
    assert!(!home.join(".claude/.credentials.json").exists());
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, false, None)
            .await
            .unwrap();
    }
    for file in FILES {
        assert!(!home.join(file).exists());
    }
}

#[tokio::test]
async fn repeated_edits_and_restart_restore_the_first_sign_in_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let originals = [
        r#"{"auth_mode":"chatgpt","tokens":{"account_id":"personal"},"other":true}"#,
        "# keep this\nmodel_provider = 'personal'\n[features]\nother = true\n",
        r#"{"env":{"ANTHROPIC_API_KEY":"personal","other":"on"},"permissions":{"deny":[]}}"#,
        r#"{"other":{"type":"api","key":"personal"}}"#,
        r#"{"providers":{"other":{"name":"Own"}},"theme":"own"}"#,
    ];
    for (file, data) in FILES.into_iter().zip(originals) {
        write(home, file, data);
    }
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("first")).await.unwrap().id;
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    check(home, "first");
    assert_eq!(json_file(home, CODEX_AUTH)["other"], true);
    assert!(read(home, CODEX_CONFIG).contains("# keep this"));
    assert_eq!(json_file(home, CLAUDE)["env"]["other"], "on");
    assert_eq!(json_file(home, OPEN_AUTH)["other"]["type"], "api");
    assert_eq!(
        json_file(home, OPEN_CONFIG)["providers"]["other"]["name"],
        "Own"
    );
    let before = FILES.map(|file| read(home, file));
    drop(service);
    let service = open(home, &secrets);
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    assert!(before == FILES.map(|file| read(home, file)));
    let next = profile("second");
    service
        .update_profile(
            &id,
            ProxyProfilePatch {
                base_url: Some(next.base_url),
                api_key: next.api_key,
                ..ProxyProfilePatch::empty()
            },
        )
        .await
        .unwrap();
    check(home, "second");
    service.remove_profile(&id).await.unwrap();
    for (file, data) in FILES.into_iter().zip(originals) {
        assert!(read(home, file) == data, "{file}");
    }
}

#[tokio::test]
async fn invalid_files_reject_the_whole_edit_without_exposing_their_contents() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let id = service.add_profile(profile("first")).await.unwrap().id;
    let corrupt = format!("{{invalid-{}", std::process::id());
    write(home, CODEX_CONFIG, &corrupt);
    let err = service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .unwrap_err();
    assert!(err.message.contains("Codex"));
    assert!(!format!("{err:?}").contains(&corrupt));
    assert!(!home.join(CODEX_AUTH).exists());
    assert_eq!(read(home, CODEX_CONFIG), corrupt);
    assert!(service.routed(HarnessKind::Codex).is_none());
    write(home, CODEX_CONFIG, "");
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    let before = read(home, CLAUDE);
    write(home, OPEN_AUTH, "[]");
    let err = service.remove_profile(&id).await.unwrap_err();
    assert!(err.message.contains("OpenCode"));
    assert!(read(home, CLAUDE) == before);
    assert_eq!(read(home, OPEN_AUTH), "[]");
    assert!(service.routed(HarnessKind::Codex).is_some());
}

#[tokio::test]
async fn changes_to_unrelated_settings_during_routing_survive_restoration() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let id = service.add_profile(profile("first")).await.unwrap().id;
    for kind in harness_kinds() {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    for file in [CLAUDE, CODEX_AUTH, OPEN_AUTH, OPEN_CONFIG] {
        let mut value = json_file(home, file);
        value["later"] = json!({"keep":true});
        write(home, file, &value.to_string());
    }
    write(
        home,
        CODEX_CONFIG,
        &format!("{}\nnew = true\n", read(home, CODEX_CONFIG)),
    );
    service.remove_profile(&id).await.unwrap();
    for file in [CLAUDE, CODEX_AUTH, OPEN_AUTH, OPEN_CONFIG] {
        assert!(
            json_file(home, file) == json!({"later":{"keep":true}}),
            "{file}"
        );
    }
    assert_eq!(read(home, CODEX_CONFIG).trim(), "new = true");
}

#[cfg(unix)]
#[tokio::test]
async fn accepts_linked_ancestors_and_harness_roots_but_refuses_linked_files() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let actual = tempfile::tempdir().unwrap();
    symlink(actual.path(), dir.path().join("alias")).unwrap();
    let home = &dir.path().join("alias/home");
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let id = service.add_profile(profile("first")).await.unwrap().id;
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), home.join(".codex")).unwrap();
    service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .unwrap();
    assert!(outside.path().join("auth.json").exists());
    write(outside.path(), "test", "{}");
    fs::create_dir(home.join(".claude")).unwrap();
    symlink(outside.path().join("test"), home.join(CLAUDE)).unwrap();
    let error = service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
        .await
        .unwrap_err();
    assert!(error.message.contains("is a link"));
    assert_eq!(read(outside.path(), "test"), "{}");
}

#[tokio::test]
async fn only_the_winning_profile_and_selected_key_reach_disk() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let first = service.add_profile(profile("first")).await.unwrap();
    let kind = HarnessKind::Codex;
    service
        .set_harness_override(&first.id, kind, true, None)
        .await
        .unwrap();
    let mut next = profile("second");
    let alternate = profile("alternate").api_key.unwrap();
    next.access_keys = vec![
        rein_protocol::ProxyAccessKeyDraft {
            label: "primary".into(),
            key: next.api_key.take().unwrap(),
        },
        rein_protocol::ProxyAccessKeyDraft {
            label: "alternative".into(),
            key: alternate.clone(),
        },
    ];
    let second = service.add_profile(next).await.unwrap();
    let chosen = second.access_keys[1].id.clone();
    service
        .set_harness_override(&second.id, kind, true, Some(chosen.clone()))
        .await
        .unwrap();
    assert!(json_file(home, CODEX_AUTH)["OPENAI_API_KEY"] == alternate);
    service
        .update_profile(
            &second.id,
            ProxyProfilePatch {
                remove_access_keys: vec![chosen],
                ..ProxyProfilePatch::empty()
            },
        )
        .await
        .unwrap();
    assert!(json_file(home, CODEX_AUTH)["OPENAI_API_KEY"] == profile("second").api_key.unwrap());
    service.remove_profile(&second.id).await.unwrap();
    assert!(json_file(home, CODEX_AUTH)["OPENAI_API_KEY"] == profile("first").api_key.unwrap());
    assert!(read(home, CODEX_CONFIG).contains("first.example/v1"));
    service
        .update_profile(
            &first.id,
            ProxyProfilePatch {
                clear_api_key: true,
                ..ProxyProfilePatch::empty()
            },
        )
        .await
        .unwrap();
    assert!(!home.join(CODEX_AUTH).exists());
    assert!(!home.join(CODEX_CONFIG).exists());
    assert!(service.routed(kind).is_some());
}

#[tokio::test]
async fn opencode_gets_the_selected_keys_catalogue_even_after_enable() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let server = MockServer::start().await;
    Mock::given(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":[{"id":"test-model","owned_by":"vendor"}]})),
        )
        .mount(&server)
        .await;
    let mut draft = profile("first");
    draft.management_key = None;
    draft.base_url = server.uri();
    let id = service.add_profile(draft).await.unwrap().id;
    service
        .set_harness_override(&id, HarnessKind::Opencode, true, None)
        .await
        .unwrap();
    // A view-only catalogue refresh may update the managed models but
    // cannot undo a sign-in made by another tool.
    write(home, OPEN_AUTH, r#"{"later":{"type":"api"}}"#);
    service.models(&id, None).await.unwrap();
    assert!(json_file(home, OPEN_AUTH).get("rein-cliproxy").is_none());
    assert_eq!(
        json_file(home, OPEN_CONFIG)["providers"]["rein-cliproxy"]["models"],
        json!({"test-model":{}})
    );
}

#[tokio::test]
async fn a_write_failure_restores_earlier_changes_and_aborts_the_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let files = HarnessFiles::new(
        home,
        |_| None,
        |file| {
            static WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if file.parent().unwrap().ends_with(".codex")
                && WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
            {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    let service = ProxyService::open_with_files(
        home.join("proxy"),
        Arc::new(MemorySecretStore::new()),
        DEFAULT_CAPABILITY_TTL,
        files,
    )
    .unwrap();
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(home, CODEX_AUTH, r#"{ "tokens": {} }"#);
    let old = read(home, CODEX_AUTH);
    let err = service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .unwrap_err();
    assert!(err.message.contains("Codex"));
    assert!(read(home, CODEX_AUTH) == old);
    assert!(!home.join(CODEX_CONFIG).exists());
    assert!(!home.join("proxy/codex-original.json").exists());
    assert!(service.routed(HarnessKind::Codex).is_none());
}

#[tokio::test]
async fn overrides_share_the_harness_resolver_and_name_invalid_variables() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let files = HarnessFiles::new(
        home,
        |key| match key {
            "CODEX_HOME" => Some("  ~/custom  ".into()),
            "CLAUDE_CONFIG_DIR" => Some("bad\0path".into()),
            "XDG_CONFIG_HOME" => Some(" ~/settings ".into()),
            "XDG_DATA_HOME" => Some("~/data".into()),
            _ => None,
        },
        |_| Ok(()),
    );
    let service = ProxyService::open_with_files(
        home.join("proxy"),
        Arc::new(MemorySecretStore::new()),
        DEFAULT_CAPABILITY_TTL,
        files,
    )
    .unwrap();
    let id = service.add_profile(profile("local")).await.unwrap().id;
    for kind in [HarnessKind::Codex, HarnessKind::Opencode] {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    assert!(
        service
            .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
            .await
            .unwrap_err()
            .message
            .contains("CLAUDE_CONFIG_DIR")
    );
    assert!(home.join("custom/auth.json").is_file());
    assert!(home.join("settings/opencode/opencode.json").is_file());
    assert!(home.join("data/opencode/auth.json").is_file());
    for file in FILES {
        assert!(!home.join(file).exists());
    }
}

#[test]
fn only_administrators_can_change_the_shared_sign_in() {
    use rein_protocol::{ClientRequest, PairScope, ProxyProfileId};
    let profile_id = ProxyProfileId::new("profile");
    for request in [
        ClientRequest::SetProxyHarnessOverride {
            profile_id: profile_id.clone(),
            harness: HarnessKind::Codex,
            enabled: true,
            access_key: None,
        },
        ClientRequest::UpdateProxyProfile {
            profile_id: profile_id.clone(),
            patch: ProxyProfilePatch::empty(),
        },
        ClientRequest::AddProxyProfile {
            profile: profile("local"),
        },
        ClientRequest::RemoveProxyProfile { profile_id },
    ] {
        assert_eq!(request.required_scope(), PairScope::Admin);
    }
}

#[tokio::test]
async fn external_sign_ins_survive_restart_reapply_and_disable() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(
        home,
        CODEX_AUTH,
        r#"{"tokens":{"account_id":"old"},"auth_mode":"chatgpt"}"#,
    );
    write(home, CLAUDE, r#"{"env":{"ANTHROPIC_API_KEY":"old"}}"#);
    let kinds = [HarnessKind::Codex, HarnessKind::ClaudeCode];
    for kind in kinds {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
        let backup = read(home, &format!("proxy/{}-original.json", kind.slug()));
        assert!(!backup.contains(&profile("local").api_key.unwrap()));
    }
    let login = json!({"auth_mode":"chatgpt","tokens":{"account_id":"new"},"last_refresh":"later"});
    write(home, CODEX_AUTH, &login.to_string());
    let mut settings = json_file(home, CLAUDE);
    settings["env"]["ANTHROPIC_API_KEY"] = json!("new");
    write(home, CLAUDE, &settings.to_string());
    drop(service);
    let service = open(home, &secrets);
    assert!(json_file(home, CODEX_AUTH) == login);
    assert!(json_file(home, CLAUDE) == settings);
    for kind in kinds {
        let error = service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap_err();
        assert!(error.message.contains("changed outside rein"));
        service
            .set_harness_override(&id, kind, false, None)
            .await
            .unwrap();
    }
    assert!(json_file(home, CODEX_AUTH) == login);
    assert!(json_file(home, CLAUDE) == json!({"env":{"ANTHROPIC_API_KEY":"new"}}));
}

#[tokio::test]
async fn deleted_files_stay_absent_and_external_toml_edits_survive() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(home, CODEX_AUTH, r#"{"tokens":{"account_id":"old"}}"#);
    write(home, CODEX_CONFIG, "model_provider = 'old'\n");
    write(home, CLAUDE, r#"{"env":{"other":"old"}}"#);
    for kind in [HarnessKind::Codex, HarnessKind::ClaudeCode] {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    for file in [CODEX_AUTH, CLAUDE] {
        fs::rename(home.join(file), home.join(file).with_extension("moved")).unwrap();
    }
    write(
        home,
        CODEX_CONFIG,
        &read(home, CODEX_CONFIG).replace("\"openai\"", "\"new\""),
    );
    drop(service);
    let service = open(home, &secrets);
    assert!(!home.join(CODEX_AUTH).exists() && !home.join(CLAUDE).exists());
    service.remove_profile(&id).await.unwrap();
    assert!(!home.join(CODEX_AUTH).exists() && !home.join(CLAUDE).exists());
    assert_eq!(read(home, CODEX_CONFIG).trim(), "model_provider = \"new\"");
}

#[tokio::test]
async fn nested_opencode_settings_survive_restart_and_disable() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    let kind = HarnessKind::Opencode;
    service
        .set_harness_override(&id, kind, true, None)
        .await
        .unwrap();
    let mut config = json_file(home, OPEN_CONFIG);
    config["providers"]["rein-cliproxy"]["settings"]["timeout"] = json!(42);
    write(home, OPEN_CONFIG, &config.to_string());
    let mut auth = json_file(home, OPEN_AUTH);
    auth["rein-cliproxy"]["custom"] = json!(true);
    write(home, OPEN_AUTH, &auth.to_string());
    drop(service);
    let service = open(home, &secrets);
    assert!(json_file(home, OPEN_CONFIG) == config);
    service.remove_profile(&id).await.unwrap();
    assert!(
        json_file(home, OPEN_CONFIG)
            == json!({"providers":{"rein-cliproxy":{"settings":{"timeout":42}}}})
    );
    assert!(json_file(home, OPEN_AUTH) == json!({"rein-cliproxy":{"custom":true}}));
}

#[tokio::test]
async fn routing_preserves_json_key_order() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let service = open(home, &Arc::new(MemorySecretStore::new()));
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(
        home,
        CLAUDE,
        r#"{"zebra":1,"env":{"ANTHROPIC_API_KEY":"old","zulu":1,"alpha":2},"beta":2,"array":[{"zulu2":1,"alpha2":2}]}"#,
    );
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
        .await
        .unwrap();
    let routed = read(home, CLAUDE);
    assert!(routed.find("zebra") < routed.find("beta"));
    assert!(routed.find("zulu") < routed.find("alpha"));
    assert!(routed.find("zulu2") < routed.find("alpha2"));
    write(
        home,
        CLAUDE,
        &routed.replace(r#""beta": 2"#, r#""beta": 3"#),
    );
    service.remove_profile(&id).await.unwrap();
    let restored = read(home, CLAUDE);
    assert!(restored.find("zebra") < restored.find("beta"));
    assert!(restored.find("zulu") < restored.find("alpha"));
    assert!(restored.find("zulu2") < restored.find("alpha2"));
}

#[tokio::test]
async fn opencode_refuses_jsonc_without_changing_either_file() {
    for path in [OPEN_CONFIG, ".config/opencode/opencode.jsonc"] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let service = open(home, &Arc::new(MemorySecretStore::new()));
        let id = service.add_profile(profile("local")).await.unwrap().id;
        let contents = if path == OPEN_CONFIG {
            "{// note\n}"
        } else {
            "{}"
        };
        write(home, path, contents);
        let error = service
            .set_harness_override(&id, HarnessKind::Opencode, true, None)
            .await
            .unwrap_err();
        assert!(error.message.contains("OpenCode") && error.message.contains("safely"));
        assert_eq!(read(home, path), contents);
        assert!(!home.join(OPEN_AUTH).exists());
    }
}

#[tokio::test]
async fn retirement_failure_rolls_back_and_cannot_replay_over_a_new_sign_in() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FAIL: AtomicBool = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let files = HarnessFiles::new(
        home,
        |_| None,
        |path| {
            if path.parent().unwrap().ends_with("proxy") && FAIL.swap(false, Ordering::SeqCst) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    );
    let service = ProxyService::open_with_files(
        home.join("proxy"),
        secrets.clone(),
        DEFAULT_CAPABILITY_TTL,
        files,
    )
    .unwrap();
    let id = service.add_profile(profile("local")).await.unwrap().id;
    let kind = HarnessKind::Codex;
    write(home, CODEX_AUTH, r#"{"tokens":{"account_id":"old"}}"#);
    service
        .set_harness_override(&id, kind, true, None)
        .await
        .unwrap();
    let routed = FILES[..2]
        .iter()
        .map(|file| read(home, file))
        .collect::<Vec<_>>();
    FAIL.store(true, Ordering::SeqCst);
    assert!(
        service
            .set_harness_override(&id, kind, false, None)
            .await
            .is_err()
    );
    assert!(service.routed(kind).is_some());
    assert!(
        routed
            == FILES[..2]
                .iter()
                .map(|file| read(home, file))
                .collect::<Vec<_>>()
    );
    let fresh = r#"{"tokens":{"account_id":"new"},"auth_mode":"chatgpt"}"#;
    write(home, CODEX_AUTH, fresh);
    drop(service);
    let service = open(home, &secrets);
    assert!(read(home, CODEX_AUTH) == fresh);
    service
        .set_harness_override(&id, kind, false, None)
        .await
        .unwrap();
    drop(service);
    let _service = open(home, &secrets);
    assert!(json_file(home, CODEX_AUTH)["tokens"]["account_id"] == "new");
}

#[tokio::test]
async fn disabling_after_a_home_change_retires_without_writing_either_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    let kind = HarnessKind::Codex;
    write(home, CODEX_AUTH, r#"{"tokens":{}}"#);
    service
        .set_harness_override(&id, kind, true, None)
        .await
        .unwrap();
    let routed = read(home, CODEX_AUTH);
    drop(service);
    let moved = home.join("new");
    write(&moved, CODEX_AUTH, "{}");
    let service = ProxyService::open_with_files(
        home.join("proxy"),
        secrets.clone(),
        DEFAULT_CAPABILITY_TTL,
        HarnessFiles::at(&moved),
    )
    .unwrap();
    service
        .set_harness_override(&id, kind, false, None)
        .await
        .unwrap();
    assert!(read(home, CODEX_AUTH) == routed);
    assert!(read(&moved, CODEX_AUTH) == "{}");
    let retired = fs::read_dir(home.join("proxy"))
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("codex-retired-")
        })
        .expect("saved for manual recovery");
    assert!(
        fs::read_to_string(retired.path())
            .unwrap()
            .contains("tokens")
    );
    drop(service);
    let _service = open(home, &secrets);
    assert!(read(home, CODEX_AUTH) == routed);
}

#[tokio::test]
async fn metadata_failure_after_file_edits_rolls_back_the_route_and_backup() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let files = HarnessFiles::new(
        home,
        |_| None,
        |path| {
            // Fail the real metadata write only once the routed auth file is visible.
            let home = path.parent().unwrap().parent().unwrap();
            if home.join(CODEX_AUTH).is_file() && read(home, CODEX_AUTH).contains("apikey") {
                fs::create_dir_all(home.join("proxy/proxy-profiles.json.tmp"))?;
            }
            Ok(())
        },
    );
    let service = ProxyService::open_with_files(
        home.join("proxy"),
        secrets.clone(),
        DEFAULT_CAPABILITY_TTL,
        files,
    )
    .unwrap();
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(home, CODEX_AUTH, r#"{"tokens":{}}"#);
    let kind = HarnessKind::Codex;
    assert!(
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .is_err()
    );
    assert!(home.join("proxy/proxy-profiles.json.tmp").is_dir());
    assert!(read(home, CODEX_AUTH) == r#"{"tokens":{}}"#);
    assert!(!home.join(CODEX_CONFIG).exists());
    assert!(!home.join("proxy/codex-original.json").exists());
    assert!(service.routed(kind).is_none());
    drop(service);
    fs::rename(
        home.join("proxy/proxy-profiles.json.tmp"),
        home.join("blocker"),
    )
    .unwrap();
    let service = open(home, &secrets);
    assert!(service.routed(kind).is_none());
}

async fn routed_catalog(
    home: &Path,
    secrets: &Arc<MemorySecretStore>,
) -> (
    ProxyService,
    rein_protocol::ProxyProfileId,
    wiremock::MockServer,
) {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
    let service = open(home, secrets);
    let server = MockServer::start().await;
    Mock::given(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":[{"id":"first-model","owned_by":"vendor"}]})),
        )
        .mount(&server)
        .await;
    let mut draft = profile("first");
    draft.management_key = None;
    draft.base_url = server.uri();
    let id = service.add_profile(draft).await.unwrap().id;
    service
        .set_harness_override(&id, HarnessKind::Opencode, true, None)
        .await
        .unwrap();
    service.models(&id, None).await.unwrap();
    service.catalogs_persisted().await;
    (service, id, server)
}

#[tokio::test]
async fn rename_and_missing_cache_keep_opencode_models_through_restart() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let (service, id, _server) = routed_catalog(home, &secrets).await;
    service
        .update_profile(
            &id,
            ProxyProfilePatch {
                name: Some("renamed".into()),
                ..ProxyProfilePatch::empty()
            },
        )
        .await
        .unwrap();
    service.catalogs_persisted().await;
    drop(service);
    let service = open(home, &secrets);
    assert_eq!(service.model_ids(&id, None), ["first-model"]);
    assert!(read(home, OPEN_CONFIG).contains("first-model"));
    service.invalidate(&id);
    service.catalogs_persisted().await;
    drop(service);
    let _service = open(home, &secrets);
    assert!(read(home, OPEN_CONFIG).contains("first-model"));
}

#[tokio::test]
async fn an_endpoint_or_secret_change_never_reuses_old_models_even_with_a_stale_disk_cache() {
    for patch in [
        ProxyProfilePatch {
            base_url: Some("https://second.example".into()),
            ..ProxyProfilePatch::empty()
        },
        ProxyProfilePatch {
            api_key: profile("second").api_key,
            ..ProxyProfilePatch::empty()
        },
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let secrets = Arc::new(MemorySecretStore::new());
        let (service, id, _server) = routed_catalog(home, &secrets).await;
        let cache = read(home, "proxy/proxy-models.json");
        service.update_profile(&id, patch).await.unwrap();
        assert!(!read(home, OPEN_CONFIG).contains("first-model"));
        service.catalogs_persisted().await;
        drop(service);
        write(home, "proxy/proxy-models.json", &cache);
        let service = open(home, &secrets);
        assert!(service.cached_models(&id, None).is_none());
        assert!(!read(home, OPEN_CONFIG).contains("first-model"));
    }
}

#[tokio::test]
async fn successful_catalog_reads_survive_unsafe_or_externally_edited_opencode_settings() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let (service, id, _server) = routed_catalog(home, &secrets).await;
    let mut config = json_file(home, OPEN_CONFIG);
    config["providers"]["rein-cliproxy"]["models"] = json!({"custom":{}});
    for text in [config.to_string(), "{// note\n}".to_owned()] {
        write(home, OPEN_CONFIG, &text);
        let catalog = service.models(&id, None).await.unwrap();
        assert_eq!(catalog.models[0].id, "first-model");
        assert!(read(home, OPEN_CONFIG) == text);
    }
    service.catalogs_persisted().await;
}

#[tokio::test]
async fn disabling_never_combines_a_new_api_key_with_an_old_login() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    write(
        home,
        CODEX_AUTH,
        r#"{"auth_mode":"chatgpt","tokens":{"account_id":"old"},"last_refresh":"old"}"#,
    );
    write(home, CLAUDE, r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"old"}}"#);
    for kind in [HarnessKind::Codex, HarnessKind::ClaudeCode] {
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
    }
    let new_key = profile("external").api_key.unwrap();
    let login = json!({"auth_mode":"apikey","OPENAI_API_KEY":new_key});
    write(home, CODEX_AUTH, &login.to_string());
    let mut settings = json_file(home, CLAUDE);
    settings["env"]["ANTHROPIC_API_KEY"] = json!(new_key);
    write(home, CLAUDE, &settings.to_string());
    service.remove_profile(&id).await.unwrap();
    assert!(json_file(home, CODEX_AUTH) == login);
    assert!(json_file(home, CLAUDE) == json!({"env":{"ANTHROPIC_API_KEY":new_key}}));
}

#[tokio::test]
async fn a_leftover_retirement_marker_is_inert_and_the_next_enable_starts_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let login = r#"{"tokens":{"account_id":"new"}}"#;
    write(home, CODEX_AUTH, login);
    write(home, "proxy/codex-original.json", r#"{"retired":true}"#);
    let service = open(home, &secrets);
    assert!(read(home, CODEX_AUTH) == login);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .unwrap();
    service.remove_profile(&id).await.unwrap();
    assert!(read(home, CODEX_AUTH) == login);
}

async fn check_conflicting_restore(kind: HarnessKind, change_endpoint: bool) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let id = service.add_profile(profile("local")).await.unwrap().id;
    let old = profile("personal").api_key.unwrap();
    let new = profile("external").api_key.unwrap();
    let claude = kind == HarnessKind::ClaudeCode;
    if claude {
        write(
            home,
            CLAUDE,
            &json!({"env":{
                "ANTHROPIC_API_KEY":old, "ANTHROPIC_BASE_URL":"https://personal.example"
            }})
            .to_string(),
        );
    } else {
        write(
            home,
            CODEX_AUTH,
            &json!({"OPENAI_API_KEY":old,"auth_mode":"apikey"}).to_string(),
        );
        write(
            home,
            CODEX_CONFIG,
            "openai_base_url = 'https://personal.example/v1'\nmodel_provider = 'personal'\n",
        );
    }
    service
        .set_harness_override(&id, kind, true, None)
        .await
        .unwrap();
    let auth = if claude { CLAUDE } else { CODEX_AUTH };
    let config = if claude { CLAUDE } else { CODEX_CONFIG };
    let (file, from, to) = if change_endpoint {
        (config, "local.example".to_owned(), "outside.example")
    } else {
        (auth, profile("local").api_key.unwrap(), new.as_str())
    };
    write(home, file, &read(home, file).replace(&from, to));
    let result = service
        .set_harness_override(&id, kind, false, None)
        .await
        .unwrap();
    let note = result
        .harnesses
        .iter()
        .find(|entry| entry.harness == kind)
        .unwrap()
        .note
        .as_deref()
        .unwrap();
    assert!(note.contains(if change_endpoint {
        "endpoint changed"
    } else {
        "sign-in changed"
    }));
    drop(service);
    let _service = open(home, &secrets);
    assert!(read(home, file).contains(to));
    for path in [auth, config] {
        let text = fs::read_to_string(home.join(path)).unwrap_or_default();
        assert!(!text.contains(&old));
        assert!(!text.contains("personal"));
        assert!(!text.contains(&profile("local").api_key.unwrap()));
        assert!(!text.contains("local.example"));
    }
    let retired = fs::read_dir(home.join("proxy"))
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{}-retired-", kind.slug()))
        })
        .expect("original saved for manual recovery");
    let backup: Value = serde_json::from_str(&fs::read_to_string(retired.path()).unwrap()).unwrap();
    assert!(backup["originals"].to_string().contains(&old));
    assert_eq!(
        backup["retired_reason"],
        if change_endpoint {
            "endpoint_changed"
        } else {
            "sign_in_changed"
        }
    );
}

#[tokio::test]
async fn claude_endpoint_change_keeps_the_original_key_off_disk_except_in_recovery() {
    check_conflicting_restore(HarnessKind::ClaudeCode, true).await;
}

#[tokio::test]
async fn codex_endpoint_change_does_not_restore_the_old_auth_file() {
    check_conflicting_restore(HarnessKind::Codex, true).await;
}

#[tokio::test]
async fn claude_replacement_key_does_not_inherit_the_previous_endpoint() {
    check_conflicting_restore(HarnessKind::ClaudeCode, false).await;
}

#[tokio::test]
async fn codex_replacement_key_does_not_inherit_the_previous_endpoint() {
    check_conflicting_restore(HarnessKind::Codex, false).await;
}

async fn disable_after_outside_login(winner_first: bool) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let secrets = Arc::new(MemorySecretStore::new());
    let service = open(home, &secrets);
    let kind = HarnessKind::Codex;
    let fallback = service.add_profile(profile("fallback")).await.unwrap().id;
    let winner = service.add_profile(profile("winner")).await.unwrap().id;
    for id in [&fallback, &winner] {
        service
            .set_harness_override(id, kind, true, None)
            .await
            .unwrap();
    }
    assert!(read(home, CODEX_CONFIG).contains("winner.example"));
    let login = json!({"auth_mode":"chatgpt","tokens":{"account_id":"external"}});
    write(home, CODEX_AUTH, &login.to_string());
    let (first, second) = if winner_first {
        (&winner, &fallback)
    } else {
        (&fallback, &winner)
    };
    service
        .set_harness_override(first, kind, false, None)
        .await
        .unwrap();
    drop(service);
    let service = open(home, &secrets);
    assert!(json_file(home, CODEX_AUTH) == login);
    assert!(
        !service
            .profile(first)
            .unwrap()
            .harnesses
            .iter()
            .find(|h| h.harness == kind)
            .unwrap()
            .enabled
    );
    assert!(
        service
            .profile(second)
            .unwrap()
            .harnesses
            .iter()
            .find(|h| h.harness == kind)
            .unwrap()
            .enabled
    );
    if winner_first {
        assert!(!home.join(CODEX_CONFIG).exists());
    } else {
        assert!(read(home, CODEX_CONFIG).contains("winner.example"));
    }
    service
        .set_harness_override(second, kind, false, None)
        .await
        .unwrap();
    drop(service);
    let service = open(home, &secrets);
    assert!(service.routed(kind).is_none());
    assert!(json_file(home, CODEX_AUTH) == login);
    assert!(!home.join(CODEX_CONFIG).exists());
    service
        .set_harness_override(&winner, kind, true, None)
        .await
        .unwrap();
    assert!(read(home, CODEX_CONFIG).contains("winner.example"));
    service
        .set_harness_override(&winner, kind, false, None)
        .await
        .unwrap();
    assert!(json_file(home, CODEX_AUTH) == login);
}

#[tokio::test]
async fn disabling_fallback_after_outside_login_leaves_winning_route_alone() {
    disable_after_outside_login(false).await;
}

#[tokio::test]
async fn disabling_winner_after_outside_login_keeps_fallback_out_of_files_across_restart() {
    disable_after_outside_login(true).await;
}

#[tokio::test]
async fn a_new_jsonc_sibling_does_not_block_opencode_disable_or_removal() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let service = open(home, &Arc::new(MemorySecretStore::new()));
        let id = service.add_profile(profile("local")).await.unwrap().id;
        let kind = HarnessKind::Opencode;
        let original = r#"{"theme":"own"}"#;
        write(home, OPEN_CONFIG, original);
        service
            .set_harness_override(&id, kind, true, None)
            .await
            .unwrap();
        let sibling = ".config/opencode/opencode.jsonc";
        let comment = "{// untouched\n}";
        write(home, sibling, comment);
        if remove {
            service.remove_profile(&id).await.unwrap();
        } else {
            service
                .set_harness_override(&id, kind, false, None)
                .await
                .unwrap();
        }
        assert_eq!(read(home, OPEN_CONFIG), original);
        assert_eq!(read(home, sibling), comment);
        assert!(!home.join(OPEN_AUTH).exists());
    }
}
