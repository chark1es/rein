//! Native routing files (ADR-171). The daemon supplies the home once. Requests
//! can select a harness and a profile, never a path or a config key.

mod edit;
mod transaction;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{ProxyError, ProxyErrorKind, service::CatalogState};
use edit::File;
use rein_protocol::{HarnessKind, ProxyModelCatalog};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
pub(crate) use transaction::Changes;
use transaction::read;

pub(crate) const KINDS: [HarnessKind; 3] = [
    HarnessKind::ClaudeCode,
    HarnessKind::Codex,
    HarnessKind::Opencode,
];

type Directory = Result<PathBuf, rein_harness::HomeError>;

/// The harness directories used by one daemon. WSL daemons use their own
/// Linux home, independently of the Windows daemon.
pub struct HarnessFiles {
    codex: Directory,
    claude: Directory,
    config: Directory,
    data: Directory,
    pub(crate) catalogs: Arc<Mutex<CatalogState>>,
    restrict: fn(&Path) -> std::io::Result<()>,
}

impl std::fmt::Debug for HarnessFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HarnessFiles").finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct Backup {
    // Verify against the computed destinations. Never take a path from disk.
    paths: Vec<PathBuf>,
    originals: Vec<Option<String>>,
}

struct Route<'a> {
    base: &'a str,
    secret: String,
    models: Map<String, Value>,
}

fn model_entries(catalog: &ProxyModelCatalog) -> Map<String, Value> {
    catalog
        .models
        .iter()
        .map(|model| (model.id.clone(), json!({})))
        .collect()
}

impl HarnessFiles {
    /// Default layout under a supplied home, ignoring environment overrides.
    pub fn at(home: &Path) -> Self {
        Self::new(home, |_| None, |_| Ok(()))
    }

    /// Resolve only the CLIs' own directory overrides. On Windows the daemon
    /// supplies its owner-only ACL setter for every staged file.
    pub fn new(
        home: &Path,
        lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
        restrict: fn(&Path) -> std::io::Result<()>,
    ) -> Self {
        let cwd = std::env::current_dir().ok();
        let harness = |kind| {
            let variable = rein_harness::home_variable(kind).expect("known harness");
            rein_harness::resolve_home(kind, home, lookup(variable).as_deref(), cwd.as_deref())
        };
        let xdg = |variable, suffix: &str| {
            rein_harness::resolve_directory(
                variable,
                home,
                home.join(suffix),
                lookup(variable).as_deref(),
                cwd.as_deref(),
            )
            .map(|root| root.join("opencode"))
        };
        Self {
            codex: harness(HarnessKind::Codex),
            claude: harness(HarnessKind::ClaudeCode),
            config: xdg("XDG_CONFIG_HOME", ".config"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
            catalogs: Arc::default(),
            restrict,
        }
    }

    pub(crate) fn refresh_models(
        &self,
        dir: &Path,
        catalog: &ProxyModelCatalog,
    ) -> Result<(), ProxyError> {
        let kind = HarnessKind::Opencode;
        let path = directory(kind, &self.config)?.join("opencode.json");
        let unavailable = || failure(kind, File::OpenConfig.error());
        let Some(saved) = read(&dir.join("opencode-original.json")).map_err(|_| unavailable())?
        else {
            return Ok(());
        };
        let backup: Backup = serde_json::from_str(&saved).map_err(|_| unavailable())?;
        if backup.paths.last() != Some(&path) {
            return Ok(());
        }
        let Some(current) = read(&path).map_err(|_| unavailable())? else {
            return Ok(());
        };
        let mut doc: serde_json::Value =
            serde_json::from_str(&current).map_err(|_| unavailable())?;
        let Some(provider) = doc
            .get_mut("providers")
            .and_then(|p| p.get_mut(edit::PROVIDER))
            .and_then(|p| p.as_object_mut())
        else {
            return Ok(());
        };
        provider.insert("models".into(), Value::Object(model_entries(catalog)));
        let mut changes = Changes::default();
        changes.push(
            kind,
            &path,
            Some(current),
            Some(serde_json::to_string_pretty(&doc).map_err(|_| unavailable())? + "\n"),
            self.restrict,
        );
        changes.apply(|| Ok(()))
    }

    pub(crate) fn plan(
        &self,
        changes: &mut Changes,
        dir: &Path,
        kind: HarnessKind,
        target: Option<(&str, &str, String, String)>,
    ) -> Result<(), ProxyError> {
        let files = match kind {
            HarnessKind::ClaudeCode => vec![(
                File::Claude,
                directory(kind, &self.claude)?.join("settings.json"),
            )],
            HarnessKind::Codex => vec![
                (
                    File::CodexAuth,
                    directory(kind, &self.codex)?.join("auth.json"),
                ),
                (
                    File::CodexConfig,
                    directory(kind, &self.codex)?.join("config.toml"),
                ),
            ],
            HarnessKind::Opencode => vec![
                (
                    File::OpenAuth,
                    directory(kind, &self.data)?.join("auth.json"),
                ),
                (
                    File::OpenConfig,
                    directory(kind, &self.config)?.join("opencode.json"),
                ),
            ],
            _ => return Ok(()),
        };
        let backup_path = dir.join(format!("{}-original.json", kind.slug()));
        let saved =
            read(&backup_path).map_err(|_| failure(kind, "cannot read the sign-in backup"))?;
        if target.is_none() && saved.is_none() {
            return Ok(());
        }
        let paths: Vec<_> = files.iter().map(|(_, path)| path.clone()).collect();
        let current: Vec<_> = files
            .iter()
            .map(|(file, path)| {
                read(path).map_err(|error| {
                    if error.get_ref().is_some_and(|e| e.is::<transaction::Link>()) {
                        failure(kind, "cannot edit the file because it is a link")
                    } else {
                        failure(kind, file.error())
                    }
                })
            })
            .collect::<Result<_, _>>()?;
        let backup = if let Some(saved) = &saved {
            let backup: Backup = serde_json::from_str(saved)
                .map_err(|_| failure(kind, "cannot read the sign-in backup"))?;
            if backup.paths != paths || backup.originals.len() != files.len() {
                return Err(failure(
                    kind,
                    "cannot use a backup from a different harness folder",
                ));
            }
            backup
        } else {
            let backup = Backup {
                paths,
                originals: current.clone(),
            };
            let text = serde_json::to_string(&backup)
                .map_err(|_| failure(kind, "cannot save the sign-in backup"))?;
            changes.push(kind, &backup_path, None, Some(text), self.restrict);
            backup
        };
        let route = target.map(|(id, base, key, secret)| {
            let models = if kind == HarnessKind::Opencode {
                self.catalogs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .catalogs
                    .get(&(id.to_owned(), Some(key)))
                    .map(model_entries)
                    .unwrap_or_default()
            } else {
                Map::new()
            };
            Route {
                base,
                secret,
                models,
            }
        });
        // Switch Codex to the proxy key before redirecting requests. Undo in
        // reverse order so the personal login never points at the proxy.
        let mut order: Vec<_> = (0..files.len()).collect();
        if route.is_none() {
            order.reverse();
        }
        for i in order {
            let (file, path) = &files[i];
            let content = file
                .render(
                    current[i].as_deref(),
                    backup.originals[i].as_deref(),
                    route.as_ref(),
                )
                .map_err(|_| failure(kind, file.error()))?;
            changes.push(kind, path, current[i].clone(), content, self.restrict);
        }
        if route.is_none() {
            changes.retire(kind, &backup_path, saved, self.restrict);
        }
        Ok(())
    }
}

fn directory(kind: HarnessKind, dir: &Directory) -> Result<&Path, ProxyError> {
    dir.as_deref()
        .map_err(|error| failure(kind, &format!("cannot resolve {error}")))
}

fn failure(kind: HarnessKind, reason: &str) -> ProxyError {
    let name = match kind {
        HarnessKind::ClaudeCode => "Claude Code",
        HarnessKind::Codex => "Codex",
        HarnessKind::Opencode => "OpenCode",
        _ => kind.slug(),
    };
    ProxyError::new(
        ProxyErrorKind::Secret,
        format!("{name} routing failed because rein {reason}."),
    )
    .with_hint("Check the file format and permissions on this computer, then try again.")
}
