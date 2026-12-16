//! Exercise the same profile edits the daemon makes, in an isolated home.
use rein_protocol::{HarnessKind, ProxyProfileDraft};
use rein_proxy::{DEFAULT_CAPABILITY_TTL, MemorySecretStore, ProxyService, harness_kinds};
use std::sync::Arc;

#[tokio::test]
async fn routing_is_visible_to_tools_outside_rein() {
    let home = tempfile::tempdir().unwrap();
    if std::env::var_os("REIN_TEST_HOME").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "routing_is_visible_to_tools_outside_rein",
                "--nocapture",
            ])
            .env("REIN_TEST_HOME", home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("REIN_TEST_HOME").unwrap());
    let dir = home.join("proxy");
    let secrets = Arc::new(MemorySecretStore::new());
    let service = ProxyService::open(&dir, secrets.clone(), DEFAULT_CAPABILITY_TTL).unwrap();
    let key = format!("local-{}", std::process::id());
    let profile = service
        .add_profile(ProxyProfileDraft {
            name: "local".into(),
            base_url: "https://proxy.example/v1".into(),
            management_key: None,
            api_key: Some(key.clone()),
            access_keys: Vec::new(),
            default: true,
        })
        .await
        .unwrap();
    for kind in harness_kinds() {
        service
            .set_harness_override(&profile.id, kind, true, None)
            .await
            .unwrap();
        assert!(service.override_for(kind, "default").is_some());
    }
    for path in [
        ".codex/auth.json",
        ".codex/config.toml",
        ".claude/settings.json",
        ".claude/.credentials.json",
        ".local/share/opencode/auth.json",
        ".config/opencode/opencode.json",
        ".config/opencode/opencode.jsonc",
        ".gemini/antigravity-cli/settings.json",
        ".gemini/settings.json",
        "proxy/proxy-profiles.json",
        "proxy/proxy-access-keys.json",
    ] {
        eprintln!("{path}: {}", home.join(path).exists());
    }
    let files = [
        ".codex/auth.json",
        ".codex/config.toml",
        ".claude/settings.json",
        ".local/share/opencode/auth.json",
        ".config/opencode/opencode.json",
    ];
    let missing: Vec<_> = files
        .into_iter()
        .filter(|file| !home.join(file).exists())
        .collect();
    assert!(
        missing.is_empty(),
        "routing only reached child processes, missing {missing:?}"
    );
    let auth: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join(".codex/auth.json")).unwrap()).unwrap();
    assert!(auth["OPENAI_API_KEY"] == key);
    assert_eq!(auth["auth_mode"], "apikey");
    assert!(service.routed(HarnessKind::Codex).is_some());
}
