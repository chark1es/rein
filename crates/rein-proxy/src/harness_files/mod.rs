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

// Keep startup from adopting a new login while a fallback still routes
// rein sessions. Turning off the last keyed route clears the marker.
const PAUSED: &str = r#"{"paused":true}"#;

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
    last: Vec<edit::Prints>,
}

#[derive(Clone, Copy, Serialize)]
enum OutsideChange {
    #[serde(rename = "endpoint_changed")]
    Endpoint,
    #[serde(rename = "sign_in_changed")]
    SignIn,
    #[serde(rename = "folder_changed")]
    Folder,
}

impl OutsideChange {
    fn note(self) -> &'static str {
        match self {
            Self::Endpoint => {
                "The endpoint changed outside rein. The previous sign-in was left in a retired backup for manual recovery."
            }
            Self::SignIn => {
                "The sign-in changed outside rein. The previous sign-in was left in a retired backup for manual recovery."
            }
            Self::Folder => {
                "The harness folder changed. The previous sign-in was left in a retired backup without editing either folder."
            }
        }
    }
}

struct Route<'a> {
    base: &'a str,
    secret: String,
    models: Option<Map<String, Value>>,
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
        let backup_path = dir.join("opencode-original.json");
        let Some(saved) = read(&backup_path).map_err(|_| unavailable())? else {
            return Ok(());
        };
        let mut backup: Backup = serde_json::from_str(&saved).map_err(|_| unavailable())?;
        if backup.paths.last() != Some(&path) {
            return Ok(());
        }
        let Some(current) = read(&path).map_err(|_| unavailable())? else {
            return Ok(());
        };
        check_plain_json(&path)?;
        let content = edit::refresh(
            &current,
            Value::Object(model_entries(catalog)),
            backup.last.last_mut().ok_or_else(unavailable)?,
        )
        .map_err(|error| edit_error(kind, &File::OpenConfig, error))?;
        let mut changes = Changes::default();
        let updated = serde_json::to_string(&backup).map_err(|_| unavailable())?;
        changes.push(
            kind,
            &backup_path,
            Some(saved),
            Some(updated),
            self.restrict,
            false,
        );
        changes.push(
            kind,
            &path,
            Some(current),
            Some(content),
            self.restrict,
            false,
        );
        changes.apply(|| Ok(())).map(drop)
    }

    fn save_recovery(
        &self,
        changes: &mut Changes,
        dir: &Path,
        kind: HarnessKind,
        backup: &Backup,
        reason: OutsideChange,
    ) -> Result<(), ProxyError> {
        use sha2::{Digest, Sha256};
        #[derive(Serialize)]
        struct Retired<'a> {
            #[serde(flatten)]
            backup: &'a Backup,
            retired_reason: OutsideChange,
        }
        let text = serde_json::to_string(&Retired {
            backup,
            retired_reason: reason,
        })
        .map_err(|_| failure(kind, "cannot save the original sign-in"))?;
        // Derive the destination from daemon data, never a stored path.
        let digest = hex::encode(Sha256::digest(&text));
        let retired = dir.join(format!("{}-retired-{digest}.json", kind.slug()));
        let before = read(&retired).map_err(|_| failure(kind, "cannot read a retired backup"))?;
        changes.push(kind, &retired, before, Some(text), self.restrict, true);
        changes.notices.push((kind, reason.note()));
        Ok(())
    }

    pub(crate) fn plan(
        &self,
        changes: &mut Changes,
        dir: &Path,
        kind: HarnessKind,
        target: Option<(&str, &str, String)>,
        fallback: bool,
        secret: impl FnOnce(&str, &str) -> Result<String, ProxyError>,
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
        if saved.as_deref() == Some(PAUSED) {
            if target.is_none() {
                changes.retire(kind, &backup_path, saved, self.restrict);
            } else if !fallback {
                return Err(
                    failure(kind, "found a sign-in or setting that changed outside rein")
                        .with_hint("Turn routing off on every profile before turning it back on."),
                );
            }
            return Ok(());
        }
        let paths: Vec<_> = files.iter().map(|(_, path)| path.clone()).collect();
        let active = saved
            .as_deref()
            .filter(|text| *text != transaction::RETIRED);
        let previous = active
            .map(serde_json::from_str::<Backup>)
            .transpose()
            .map_err(|_| failure(kind, "cannot read the sign-in backup"))?;
        if target.is_none() && previous.is_none() {
            return Ok(());
        }
        if let Some(backup) = &previous {
            if backup.paths != paths {
                if target.is_some() {
                    return Err(failure(kind, "cannot use a backup from a different harness folder")
                        .with_hint("Restore the previous folder setting or turn routing off to set the backup aside."));
                }
                self.save_recovery(changes, dir, kind, backup, OutsideChange::Folder)?;
                changes.retire(kind, &backup_path, saved, self.restrict);
                return Ok(());
            }
            if backup.originals.len() != files.len()
                || backup.last.len() != files.len()
                || backup.last.iter().any(edit::Prints::is_empty)
            {
                return Err(failure(kind, "cannot read the sign-in backup"));
            }
        }
        let mut current: Vec<_> = files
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
        let mut backup = previous.unwrap_or_else(|| Backup {
            paths,
            originals: current.clone(),
            last: vec![edit::Prints::new(); files.len()],
        });
        let mut pause = false;
        let mut recovery = None;
        if target.is_none() || (fallback && active.is_some()) {
            // Inspect the endpoint first so the result names a changed
            // destination even when the credential was also replaced.
            for (i, (file, _)) in files.iter().enumerate().rev() {
                if let Some(reason) = file
                    .conflict(current[i].as_deref(), &backup.last[i])
                    .map_err(|error| edit_error(kind, file, error))?
                {
                    self.save_recovery(changes, dir, kind, &backup, reason)?;
                    recovery = Some(reason);
                    pause = fallback;
                    break;
                }
                if fallback
                    && file
                        .settings_changed(current[i].as_deref(), &backup.last[i])
                        .map_err(|error| edit_error(kind, file, error))?
                {
                    pause = true;
                }
            }
        }
        // A sibling can shadow a new route. It has no bearing on undoing
        // edits to the plain JSON file, which render still validates.
        if target.is_some()
            && !pause
            && kind == HarnessKind::Opencode
            && let Err(error) = check_plain_json(&files[1].1)
        {
            if !fallback || active.is_none() {
                return Err(error);
            }
            pause = true;
        }
        let route = if let Some((id, base, key)) = target.filter(|_| !pause) {
            let secret = secret(id, &key)?;
            let models = if kind == HarnessKind::Opencode {
                self.catalogs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .for_route(id, key, base, &secret)
                    .map(model_entries)
            } else {
                None
            };
            Some(Route {
                base,
                secret,
                models,
            })
        } else {
            None
        };
        // Switch Codex to the proxy key before redirecting requests. Undo in
        // reverse order so the personal login never points at the proxy.
        let mut order: Vec<_> = (0..files.len()).collect();
        if route.is_none() {
            order.reverse();
        }
        let mut edits = Vec::new();
        for i in order {
            let (file, path) = &files[i];
            let content = file
                .render(
                    current[i].as_deref(),
                    backup.originals[i].as_deref(),
                    route.as_ref(),
                    recovery.is_some(),
                    &mut backup.last[i],
                )
                .map_err(|error| edit_error(kind, file, error))?;
            edits.push((path, current[i].take(), content));
        }
        let adopting = active.is_none();
        if route.is_some() {
            let text = serde_json::to_string(&backup)
                .map_err(|_| failure(kind, "cannot save the sign-in backup"))?;
            changes.push(
                kind,
                &backup_path,
                saved.clone(),
                Some(text),
                self.restrict,
                adopting,
            );
        }
        for (path, before, after) in edits {
            changes.push(kind, path, before, after, self.restrict, adopting);
        }
        if pause {
            changes.push(
                kind,
                &backup_path,
                saved,
                Some(PAUSED.into()),
                self.restrict,
                false,
            );
        } else if route.is_none() {
            changes.retire(kind, &backup_path, saved, self.restrict);
        }
        Ok(())
    }
}

fn check_plain_json(path: &Path) -> Result<(), ProxyError> {
    match std::fs::symlink_metadata(path.with_extension("jsonc")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(edit_error(
            HarnessKind::Opencode,
            &File::OpenConfig,
            edit::EditError::Jsonc,
        )),
    }
}

fn edit_error(kind: HarnessKind, file: &File, error: edit::EditError) -> ProxyError {
    match error {
        edit::EditError::Invalid => failure(kind, file.error()),
        edit::EditError::Changed => {
            failure(kind, "found a sign-in or setting that changed outside rein").with_hint(
                "Turn routing off to keep your changes, then turn it back on to use the proxy.",
            )
        }
        edit::EditError::Jsonc => failure(
            kind,
            "cannot safely edit opencode.jsonc or a config with comments or invalid JSON",
        )
        .with_hint("Use plain JSON in opencode.json and try again."),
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
