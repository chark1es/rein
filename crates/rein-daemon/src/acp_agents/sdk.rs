//! The native SDK pack lives under the daemon data directory, outside
//! thread workspaces. Only a person runs npm. The daemon supplies both
//! JavaScript files from the same release as the Rust session adapter.

use std::path::{Path, PathBuf};

use rein_harness::sdk::{BRIDGE, SDKS, Sdk, identify};
use rein_harness::setup::Platform;
use rein_protocol::{AcpAgentSpec, ProtoError, ProtoErrorCode, ProviderCatalogEntry};
use serde_json::{Value, json};

use super::{providers::typed, resolve_acp_command};

fn directory(settings: &Path, sdk: &Sdk) -> std::io::Result<PathBuf> {
    let data = settings.parent().unwrap_or_else(|| Path::new("."));
    Ok(std::path::absolute(data)?.join("provider-sdk").join(sdk.id))
}

fn installed(root: &Path, sdk: &Sdk) -> bool {
    let manifest = root
        .join("node_modules")
        .join(sdk.package)
        .join("package.json");
    std::fs::read(manifest)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|pkg| pkg["name"] == sdk.package && pkg["version"] == sdk.version)
}

pub(super) fn catalog(settings: &Path, agents: &[AcpAgentSpec]) -> Vec<ProviderCatalogEntry> {
    let node = resolve_acp_command("node").map(|path| path.display().to_string());
    SDKS.iter()
        .filter_map(|sdk| {
            let root = directory(settings, sdk).ok()?;
            let script = root.join("rein-sdk.mjs");
            let mut agent = AcpAgentSpec {
                id: sdk.id.into(),
                name: sdk.name.into(),
                command: "node".into(),
                args: vec![script.to_str()?.to_owned()],
                env: Default::default(),
                working_dir: Default::default(),
            };
            let package = format!("{}@{}", sdk.package, sdk.version);
            let mut missing = Vec::new();
            if node.is_none() {
                missing.push("node".to_owned());
            }
            if sdk.id == "muse-sdk" {
                if let Some(program) = resolve_acp_command("muse") {
                    agent
                        .env
                        .insert("REIN_MUSE_COMMAND".into(), program.display().to_string());
                } else {
                    missing.push("muse >= 1.4.8".into());
                }
            }
            let needs_package = !installed(&root, sdk);
            if needs_package {
                missing.push(package.clone());
            }
            let install_command = typed(
                &[
                    "npm",
                    "install",
                    "--prefix",
                    root.to_str()?,
                    "--save-exact",
                    "--include=optional",
                    "--no-audit",
                    "--no-fund",
                    &package,
                ],
                Platform::current(),
            );
            let configured = agents
                .iter()
                .filter(|spec| spec.args == agent.args && identify(spec).is_some())
                .map(|spec| spec.id.clone())
                .collect();
            Some(ProviderCatalogEntry {
                id: sdk.id.into(),
                name: sdk.name.into(),
                agent,
                path: node.clone(),
                missing,
                configured,
                registry_id: None,
                install_command: install_command.filter(|_| needs_package),
                sign_in_command: sdk.sign_in.into(),
                docs_url: sdk.docs.into(),
                modes: sdk.modes.to_vec(),
                limitations: Vec::new(),
            })
        })
        .collect()
}

pub(super) fn prepare_for_save(settings: &Path, spec: &AcpAgentSpec) -> Result<(), ProtoError> {
    prepare(settings, spec).map_err(|error| {
        ProtoError::plain(
            ProtoErrorCode::Internal,
            format!("Could not prepare the SDK driver: {error}"),
        )
    })
}

pub(super) fn prepare(settings: &Path, spec: &AcpAgentSpec) -> std::io::Result<()> {
    let Some(sdk) = identify(spec) else {
        return Ok(());
    };
    let root = directory(settings, sdk)?;
    // Never write to a directory supplied by a client, even if its name
    // happens to match one of the built-in launchers.
    let entry = root.join("rein-sdk.mjs");
    if Path::new(&spec.args[0]) != entry {
        return Ok(());
    }
    for path in [root.parent().expect("SDK has a parent"), root.as_path()] {
        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !std::fs::symlink_metadata(path)?.is_dir() {
            return Err(std::io::Error::other("Expected a provider directory"));
        }
    }
    let metadata = json!({
        "name": sdk.name,
        "pkg": sdk.package,
        "version": sdk.version,
        "image": true,
        "context": true,
        "http": true,
    });
    let host = format!("{BRIDGE}\nrun({metadata});\n");
    for (file, source) in [
        (root.join("driver.mjs"), sdk.driver),
        (entry, host.as_str()),
    ] {
        if std::fs::read_to_string(&file).as_deref().ok() != Some(source) {
            crate::text_generation::write_atomic(&file, source.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_reads_only_and_add_supplies_the_bridge_without_downloading() {
        let data = tempfile::tempdir().unwrap();
        let settings = data.path().join("acp-agents.json");
        let entries = catalog(&settings, &[]);
        assert_eq!(entries.len(), SDKS.len());
        assert!(!data.path().join("provider-sdk").exists());
        for entry in entries {
            let sdk = identify(&entry.agent).expect("SDK launcher");
            let root = directory(&settings, sdk).unwrap();
            let package = format!("{}@{}", sdk.package, sdk.version);
            assert!(entry.missing.contains(&package));
            assert!(entry.install_command.as_deref().unwrap().contains(&package));
            prepare(&settings, &entry.agent).unwrap();
            assert_eq!(
                std::fs::read_to_string(root.join("driver.mjs")).unwrap(),
                sdk.driver
            );
            let script = std::fs::read_to_string(root.join("rein-sdk.mjs")).unwrap();
            assert!(script.contains(sdk.package));
            assert!(!root.join("node_modules").exists());

            let module = root.join("node_modules").join(sdk.package);
            std::fs::create_dir_all(&module).unwrap();
            let manifest = module.join("package.json");
            for version in ["0.0.1", sdk.version] {
                let body = json!({ "name": sdk.package, "version": version });
                std::fs::write(&manifest, body.to_string()).unwrap();
                let refreshed = catalog(&settings, std::slice::from_ref(&entry.agent))
                    .into_iter()
                    .find(|row| row.id == sdk.id)
                    .unwrap();
                assert_eq!(refreshed.configured, [sdk.id]);
                assert_eq!(refreshed.missing.contains(&package), version != sdk.version);
                assert_eq!(refreshed.install_command.is_some(), version != sdk.version);
            }
            let mut edited = entry.agent;
            edited.args = vec![data.path().join("other.mjs").display().to_string()];
            assert!(identify(&edited).is_none());
        }
    }
}
