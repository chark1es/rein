//! How the Windows installer runs when an update installs (ADR-085).
//!
//! The updater plugin reads `plugins.updater.windows.installMode` from the
//! config once, when it is built, and has no runtime setter. So the shell
//! chooses the mode for the running build before the plugin exists, from the
//! bundle the build was installed with (`tauri::utils::platform::bundle_type`):
//!
//! - **NSIS** (`rein_<v>_x64-setup.exe`, per-user, the default download):
//!   `quiet`. The plugin passes `/S /UPDATE /R /ARGS …`, so the installer runs
//!   with no window at all and relaunches rein when it is done, as T3 Code's
//!   `quitAndInstall({ isSilent: true, isForceRunAfter: true })` does. Tauri's
//!   NSIS template kills a running rein without asking under `/S`, skips every
//!   page, and starts the app again from `.onInstSuccess` when `/R` is given.
//! - **MSI** and anything unknown: `passive`. An MSI is per-machine and needs
//!   an administrator; `msiexec /quiet` started from an unelevated app cannot
//!   show the UAC prompt and fails, while `/passive` shows a progress bar and
//!   asks for elevation.
//!
//! Each install type downloads its own bundle (`windows-x86_64-nsis` or
//! `windows-x86_64-msi` in `latest.json`), so the mode always matches the file
//! the plugin will run. Other platforms ignore the setting.

use serde_json::{Map, Value};
use tauri::utils::config::BundleType;

/// The plugin's name for an install mode.
pub fn windows_install_mode(bundle: Option<BundleType>) -> &'static str {
    match bundle {
        Some(BundleType::Nsis) => "quiet",
        _ => "passive",
    }
}

/// Writes `mode` into the updater's plugin config, keeping every other key.
///
/// A config with no `updater` entry is left alone: the plugin then is not
/// configured at all, and inventing an entry would make it fail to start on
/// the missing endpoint and key.
pub fn apply_windows_install_mode(
    plugins: &mut std::collections::HashMap<String, Value>,
    mode: &str,
) {
    let Some(Value::Object(updater)) = plugins.get_mut("updater") else {
        return;
    };
    let windows = updater
        .entry("windows")
        .or_insert_with(|| Value::Object(Map::new()));
    if !windows.is_object() {
        *windows = Value::Object(Map::new());
    }
    if let Value::Object(windows) = windows {
        // `install-mode` is the plugin's alias; one spelling only, or the
        // plugin's serde sees a duplicate field.
        windows.remove("install-mode");
        windows.insert("installMode".to_owned(), Value::String(mode.to_owned()));
    }
}

/// Chooses the mode for this build and writes it into `context`'s config,
/// before the updater plugin reads it.
pub fn configure<R: tauri::Runtime>(context: &mut tauri::Context<R>) -> &'static str {
    let mode = windows_install_mode(tauri::utils::platform::bundle_type());
    apply_windows_install_mode(&mut context.config_mut().plugins.0, mode);
    mode
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn nsis_installs_silently_and_everything_else_passively() {
        assert_eq!(windows_install_mode(Some(BundleType::Nsis)), "quiet");
        assert_eq!(windows_install_mode(Some(BundleType::Msi)), "passive");
        assert_eq!(windows_install_mode(None), "passive", "unknown bundle");
        assert_eq!(windows_install_mode(Some(BundleType::App)), "passive");
    }

    fn plugins(updater: Value) -> HashMap<String, Value> {
        HashMap::from([("updater".to_owned(), updater)])
    }

    #[test]
    fn the_mode_replaces_a_committed_one_and_keeps_the_rest() {
        let mut config = plugins(serde_json::json!({
            "endpoints": ["https://example.invalid/latest.json"],
            "pubkey": "key",
            "windows": { "installMode": "passive", "installerArgs": ["/X"] }
        }));
        apply_windows_install_mode(&mut config, "quiet");
        assert_eq!(
            config["updater"],
            serde_json::json!({
                "endpoints": ["https://example.invalid/latest.json"],
                "pubkey": "key",
                "windows": { "installMode": "quiet", "installerArgs": ["/X"] }
            })
        );
    }

    #[test]
    fn the_mode_is_added_when_the_config_has_none_and_the_alias_goes() {
        let mut config = plugins(serde_json::json!({ "pubkey": "key" }));
        apply_windows_install_mode(&mut config, "quiet");
        assert_eq!(config["updater"]["windows"]["installMode"], "quiet");

        let mut aliased = plugins(serde_json::json!({
            "pubkey": "key",
            "windows": { "install-mode": "passive" }
        }));
        apply_windows_install_mode(&mut aliased, "quiet");
        assert_eq!(
            aliased["updater"]["windows"],
            serde_json::json!({ "installMode": "quiet" })
        );
    }

    #[test]
    fn a_build_without_an_updater_entry_is_left_alone() {
        let mut config = HashMap::from([("deep-link".to_owned(), serde_json::json!({}))]);
        apply_windows_install_mode(&mut config, "quiet");
        assert!(!config.contains_key("updater"));
    }

    /// The value written is one the plugin's own config type reads: the
    /// plugin deserializes `plugins.updater` from the context's config when
    /// it is built (`PluginBuilder::<R, Config>` with `api.config()`).
    #[test]
    fn the_plugin_reads_the_mode_that_was_written() {
        for mode in ["quiet", "passive"] {
            let mut config = plugins(serde_json::json!({
                "endpoints": ["https://example.invalid/latest.json"],
                "pubkey": "key",
                "windows": { "installMode": "passive" }
            }));
            apply_windows_install_mode(&mut config, mode);
            let parsed: tauri_plugin_updater::Config =
                serde_json::from_value(config["updater"].clone()).expect("plugin config");
            let windows = parsed.windows.expect("windows section");
            assert_eq!(windows.install_mode.to_string(), mode);
            assert_eq!(
                windows.install_mode.nsis_args(),
                if mode == "quiet" {
                    &["/S"][..]
                } else {
                    &["/P"][..]
                }
            );
        }
    }
}
