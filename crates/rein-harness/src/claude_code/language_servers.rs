//! The person's Claude Code plugins that bring a language server (ADR-266).
//!
//! Claude Code starts one after the first edit of a matching file and asks
//! nobody. Language servers run what the project brings: its own TypeScript,
//! its build scripts and macros in Rust. Read for Claude Code 2.1.358, which
//! has no switch for them that leaves the shell to the agent, only one per
//! plugin. So in a stranger's checkout those plugins are off, and the others
//! stay. One that cannot be looked into counts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

/// The `--settings` value that turns them off, `None` when there are none.
/// `config` is Claude Code's config folder. Blocking.
pub(super) fn left_out(config: &Path) -> Option<String> {
    let plugins = config.join("plugins");
    let installed = read(&plugins.join("installed_plugins.json"));
    let installed = installed.as_ref().and_then(|file| file.get("plugins"));
    let settings = read(&config.join("settings.json"));
    let enabled = settings
        .as_ref()
        .and_then(|file| file.get("enabledPlugins"));
    let ids = |list: Option<&Value>| -> Vec<String> {
        let list = list.and_then(Value::as_object);
        list.map(|list| list.keys().cloned().collect())
            .unwrap_or_default()
    };
    // Installed ones may be on by default.
    let mut all: BTreeSet<String> = ids(installed).into_iter().chain(ids(enabled)).collect();
    // Those of the person's account at claude.ai are only folders.
    if let Ok(synced) = std::fs::read_dir(plugins.join("synced")) {
        all.extend(
            synced
                .flatten()
                .filter_map(|entry| Some(format!("{}@synced", entry.file_name().to_str()?))),
        );
    }
    let off: Map<String, Value> = all
        .into_iter()
        .filter(|id| {
            let turned_off = enabled.and_then(|list| list.get(id)) == Some(&Value::Bool(false));
            !turned_off && brings_one(&plugins, installed, id)
        })
        .map(|id| (id, Value::Bool(false)))
        .collect();
    (!off.is_empty()).then(|| json!({ "enabledPlugins": off }).to_string())
}

/// Whether the plugin `id` (`name@marketplace`) has a language server, or may
/// have one.
fn brings_one(plugins: &Path, installed: Option<&Value>, id: &str) -> bool {
    let Some((name, marketplace)) = id.rsplit_once('@') else {
        return true;
    };
    if marketplace == "synced" {
        return folder_brings_one(&plugins.join("synced").join(name));
    }
    let copies = installed.and_then(|list| list.get(id)?.as_array());
    let folders: Option<Vec<PathBuf>> = copies.and_then(|copies| {
        let path = |copy: &Value| Some(PathBuf::from(copy.get("installPath")?.as_str()?));
        copies.iter().map(path).collect()
    });
    let Some(folders) = folders.filter(|folders| !folders.is_empty()) else {
        return true;
    };
    folders.iter().any(|folder| folder_brings_one(folder))
        || listed_with_one(plugins, marketplace, name)
}

/// Whether the plugin in `folder` declares a language server itself.
fn folder_brings_one(folder: &Path) -> bool {
    if !folder.is_dir() || folder.join(".lsp.json").symlink_metadata().is_ok() {
        return true;
    }
    let manifest = folder.join(".claude-plugin/plugin.json");
    manifest.symlink_metadata().is_ok()
        && read(&manifest).is_none_or(|manifest| manifest.get("lspServers").is_some())
}

/// Whether its marketplace declares one for it, as Anthropic's does.
fn listed_with_one(plugins: &Path, marketplace: &str, name: &str) -> bool {
    let entry = || {
        let known = read(&plugins.join("known_marketplaces.json"))?;
        let at = Path::new(known.get(marketplace)?.get("installLocation")?.as_str()?).to_owned();
        // A marketplace can be the file itself.
        let file = if at.is_file() {
            at
        } else {
            at.join(".claude-plugin/marketplace.json")
        };
        let list = read(&file)?;
        let entries = list.get("plugins")?.as_array()?;
        entries
            .iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
            .cloned()
    };
    entry().is_none_or(|entry| entry.get("lspServers").is_some())
}

fn read(file: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plugins_that_may_bring_a_language_server_are_off() {
        let home = tempfile::tempdir().expect("home");
        let config = home.path();
        assert_eq!(left_out(config), None, "no plugins at all");

        let write = |at: &str, content: Value| {
            let file = config.join(at);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
            std::fs::write(file, content.to_string()).expect("file");
        };
        let store = |name: &str| config.join("store").join(name).display().to_string();
        let copy = |name: &str| json!([{ "installPath": store(name) }]);
        for name in ["listed", "own", "file", "skills", "off", "unlisted"] {
            write(
                &format!("store/{name}/.claude-plugin/plugin.json"),
                json!({ "name": name }),
            );
        }
        write(
            "store/own/.claude-plugin/plugin.json",
            json!({ "lspServers": "./servers.json" }),
        );
        write("store/file/.lsp.json", json!({}));
        write("plugins/synced/mine/skills/one.json", json!({}));
        write("plugins/synced/typed/.lsp.json", json!({}));
        write(
            "plugins/installed_plugins.json",
            json!({ "version": 2, "plugins": {
                "listed@m": copy("listed"), "own@m": copy("own"), "file@m": copy("file"),
                "skills@m": copy("skills"), "off@m": copy("off"), "gone@m": copy("gone"),
                "unlisted@m": copy("unlisted"),
            } }),
        );
        write(
            "plugins/known_marketplaces.json",
            json!({ "m": { "installLocation": config.join("market") } }),
        );
        let entry = |name: &str| json!({ "name": name });
        write(
            "market/.claude-plugin/marketplace.json",
            json!({ "plugins": [
                { "name": "listed", "lspServers": { "ts": {} } },
                { "name": "off", "lspServers": { "ts": {} } },
                entry("own"), entry("file"), entry("skills"), entry("gone"),
            ] }),
        );
        write(
            "settings.json",
            json!({ "enabledPlugins": { "skills@m": true, "off@m": false, "elsewhere@n": true } }),
        );
        let off: Value = serde_json::from_str(&left_out(config).expect("some")).expect("JSON");
        let off: Vec<&String> = off["enabledPlugins"]
            .as_object()
            .expect("map")
            .keys()
            .collect();
        assert_eq!(
            off,
            [
                "elsewhere@n",
                "file@m",
                "gone@m",
                "listed@m",
                "own@m",
                "typed@synced",
                "unlisted@m"
            ]
        );
    }
}
