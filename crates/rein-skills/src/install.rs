//! Per-harness installers.
//!
//! Every harness reads a directory containing `SKILL.md`, but the parent
//! directory differs. rein never guesses a path it has not verified (ADR-034):
//! the table below mirrors the layouts recorded in `docs/skills.md`. Installs
//! are copies, not symlinks, because the `.rein-managed` marker must travel
//! with the copy and because Codex and Antigravity can share the project
//! `.agents/skills` directory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rein_protocol::HarnessKind;
use serde::{Deserialize, Serialize};

use crate::error::SkillError;
use crate::model::{MARKER_FILE, SKILL_FILE, SkillBundle, write_bundle};
use rein_protocol::SkillManifest;

/// Ownership marker written beside every managed skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedMarker {
    /// Always [`MANAGED_BY`].
    pub managed_by: String,
    /// Registry id that owns the copy.
    pub skill_id: String,
    /// Frontmatter name at install time.
    pub skill_name: String,
    /// Installed content version.
    pub version: String,
    /// Harnesses that share this directory and this copy.
    pub harnesses: Vec<HarnessKind>,
    /// When rein installed it.
    pub installed_at: DateTime<Utc>,
}

/// Value of [`ManagedMarker::managed_by`].
pub const MANAGED_BY: &str = "rein";

/// One harness's user- and project-scope directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillLayout {
    /// Harness this layout belongs to.
    pub harness: HarnessKind,
    /// The harness's own user-scope root that contains one directory per
    /// skill.
    pub user_root: Option<PathBuf>,
    /// Project-scope root, when the harness reads skills from the workspace.
    pub project_root: Option<PathBuf>,
    /// Whether the project root is shared with another harness.
    pub shared_project_root: bool,
    /// Whether the harness executable was found on this host.
    pub detected: bool,
    /// Other harnesses' user roots this harness also loads skills from
    /// (OpenCode reads Claude Code's), in its lookup order.
    pub reads_other: Vec<PathBuf>,
    /// The shared `~/.agents/skills` folder, when this harness reads it
    /// (ADR-128).
    pub shared_root: Option<PathBuf>,
}

impl SkillLayout {
    /// Every user-scope folder this harness loads skills from, its own first.
    pub fn reads(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self.user_root.iter().cloned().collect();
        roots.extend(self.reads_other.iter().cloned());
        roots.extend(self.shared_root.iter().cloned());
        roots
    }

    /// Whether this harness loads skills from `root`.
    pub fn reads_root(&self, root: &Path) -> bool {
        self.reads().iter().any(|candidate| same_dir(candidate, root))
    }
}

/// Whether two directory paths name the same folder (resolving links when
/// both exist).
pub fn same_dir(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// The shared skill folder the `skills` CLI (skills.sh) installs into and
/// Codex, OpenCode and Antigravity read: `~/.agents/skills`.
pub fn shared_root(home: &Path) -> PathBuf {
    home.join(".agents").join("skills")
}

/// Where the `skills` CLI keeps its global lock file.
pub fn skills_sh_lock(home: &Path) -> PathBuf {
    match env_path("XDG_STATE_HOME") {
        Some(state) => state.join("skills").join(".skill-lock.json"),
        None => home.join(".agents").join(".skill-lock.json"),
    }
}

/// Builds the four layouts for one home directory and optional workspace.
///
/// Which user folders each harness reads (docs/skills.md, ADR-128):
/// - Claude Code: `~/.claude/skills` only;
/// - Codex: `$CODEX_HOME/skills` and `~/.agents/skills`;
/// - OpenCode: its own folder, `~/.claude/skills` and `~/.agents/skills`;
/// - Antigravity: `~/.gemini/config/skills` and `~/.agents/skills` (1.5.20+).
pub fn detect_layouts(home: &Path, workspace: Option<&Path>) -> Vec<SkillLayout> {
    let claude_user = env_path("CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| home.join(".claude"))
        .join("skills");
    let codex_user = env_path("CODEX_HOME")
        .unwrap_or_else(|| home.join(".codex"))
        .join("skills");
    let opencode_user = env_path("OPENCODE_CONFIG_DIR")
        .or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME").map(|dir| PathBuf::from(dir).join("opencode"))
        })
        .unwrap_or_else(|| home.join(".config").join("opencode"))
        .join("skills");
    let antigravity_user = home.join(".gemini").join("config").join("skills");
    let shared = shared_root(home);

    let project = |relative: &str| workspace.map(|root| root.join(relative));
    vec![
        SkillLayout {
            harness: HarnessKind::ClaudeCode,
            user_root: Some(claude_user.clone()),
            project_root: project(".claude/skills"),
            shared_project_root: false,
            detected: command_exists("claude"),
            reads_other: Vec::new(),
            shared_root: None,
        },
        SkillLayout {
            harness: HarnessKind::Codex,
            user_root: Some(codex_user),
            project_root: project(".agents/skills"),
            shared_project_root: true,
            detected: command_exists("codex"),
            reads_other: Vec::new(),
            shared_root: Some(shared.clone()),
        },
        SkillLayout {
            harness: HarnessKind::Opencode,
            user_root: Some(opencode_user),
            project_root: project(".opencode/skills"),
            shared_project_root: false,
            detected: command_exists("opencode"),
            // OpenCode also loads Claude Code's skill folder.
            reads_other: vec![claude_user],
            shared_root: Some(shared.clone()),
        },
        SkillLayout {
            harness: HarnessKind::Antigravity,
            user_root: Some(antigravity_user),
            // `.agents/skills` is the verified first-wins project path shared
            // with Codex.
            project_root: project(".agents/skills"),
            shared_project_root: true,
            detected: command_exists("agy"),
            reads_other: Vec::new(),
            shared_root: Some(shared),
        },
    ]
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn command_exists(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let candidates: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_owned(),
        ]
    } else {
        vec![name.to_owned()]
    };
    std::env::split_paths(&path).any(|directory| {
        candidates
            .iter()
            .any(|candidate| directory.join(candidate).is_file())
    })
}

/// Turns a skill name into a safe directory name.
pub fn skill_dir_name(name: &str) -> Result<String, SkillError> {
    let mut safe = String::new();
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
            safe.push(character);
        } else if character.is_whitespace() || character == '/' || character == '\\' {
            safe.push('-');
        }
    }
    let safe = safe.trim_matches(['-', '.']).to_owned();
    if safe.is_empty() || safe == ".." {
        return Err(SkillError::InvalidSkill {
            path: name.to_owned(),
            reason: "the skill name cannot be used as a directory name".to_owned(),
        });
    }
    Ok(safe)
}

/// Reads the marker beside a skill, if present.
///
/// A skill installed before the rename carries the legacy marker name; it is
/// read the same way, and the next marker write replaces it (ADR-066).
///
/// A marker that is itself a link is not rein's (rein writes plain files) and
/// is never read: following it could make rein treat any folder as its own.
pub fn read_marker(directory: &Path) -> Option<ManagedMarker> {
    [MARKER_FILE, rein_protocol::legacy::LEGACY_SKILL_MARKER_FILE]
        .into_iter()
        .find_map(|name| {
            let path = directory.join(name);
            if is_link(&path) {
                return None;
            }
            let bytes = std::fs::read(path).ok()?;
            serde_json::from_slice(&bytes).ok()
        })
}

/// Whether either marker name in `directory` is a link.
fn marker_is_link(directory: &Path) -> bool {
    [MARKER_FILE, rein_protocol::legacy::LEGACY_SKILL_MARKER_FILE]
        .into_iter()
        .any(|name| is_link(&directory.join(name)))
}

/// Installs a bundle for one harness under `root`.
///
/// A matching managed copy is updated in place and its marker gains the
/// harness. A directory without a marker is user-owned and is never touched.
///
/// Replacing an older managed copy deletes it only when its files are exactly
/// `previous` (the version its marker names); otherwise the copy holds
/// something rein cannot rebuild and [`SkillError::Retire`] asks the caller
/// to stash it first. A link at the destination is never written through.
pub fn install_bundle(
    root: &Path,
    harness: HarnessKind,
    skill_id: &str,
    bundle: &SkillBundle,
    previous: Option<&SkillManifest>,
) -> Result<InstalledCopy, SkillError> {
    std::fs::create_dir_all(root)?;
    let version = bundle.version();
    let name = skill_dir_name(&bundle.manifest.name)?;
    let destination = root.join(&name);

    if is_link(&destination) {
        return Err(SkillError::UserOwned {
            path: destination.display().to_string(),
        });
    }
    if destination.exists() {
        let Some(marker) = read_marker(&destination) else {
            return Err(SkillError::UserOwned {
                path: destination.display().to_string(),
            });
        };
        if marker.skill_id != skill_id {
            return Err(SkillError::UserOwned {
                path: destination.display().to_string(),
            });
        }
        if marker.version == version {
            let mut marker = marker;
            if !marker.harnesses.contains(&harness) {
                marker.harnesses.push(harness);
                write_marker(&destination, &marker)?;
            }
            return Ok(InstalledCopy {
                path: destination,
                version,
            });
        }
        if !previous.is_some_and(|manifest| is_pristine(&destination, manifest)) {
            return Err(SkillError::Retire {
                path: destination.display().to_string(),
            });
        }
    }

    let staging = root.join(format!(".rein-tmp-{}", uuid::Uuid::now_v7()));
    let result = (|| {
        write_bundle(&staging, bundle)?;
        let mut harnesses = if destination.exists() {
            read_marker(&destination)
                .map(|marker| marker.harnesses)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !harnesses.contains(&harness) {
            harnesses.push(harness);
        }
        write_marker(
            &staging,
            &ManagedMarker {
                managed_by: MANAGED_BY.to_owned(),
                skill_id: skill_id.to_owned(),
                skill_name: bundle.manifest.name.clone(),
                version: version.clone(),
                harnesses,
                installed_at: Utc::now(),
            },
        )?;
        // The old copy is parked, checked, and deleted only if it is still
        // exactly `previous`; anything a harness added meanwhile keeps it.
        if destination.exists() && !delete_if_pristine(&destination, previous)? {
            return Err(SkillError::Retire {
                path: destination.display().to_string(),
            });
        }
        std::fs::rename(&staging, &destination)?;
        Ok(InstalledCopy {
            path: destination.clone(),
            version: version.clone(),
        })
    })();
    if result.is_err() && staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// Writes rein's marker into `directory`.
///
/// rein never writes through a link: not when the folder is a link, and not
/// when a marker entry in it is one. The marker is written to a new file that
/// cannot already exist and renamed into place, so a crash leaves the old
/// marker or the new one, and the rename replaces the entry itself.
fn write_marker(directory: &Path, marker: &ManagedMarker) -> Result<(), SkillError> {
    if is_link(directory) || marker_is_link(directory) {
        return Err(SkillError::UserOwned {
            path: directory.display().to_string(),
        });
    }
    let bytes = serde_json::to_vec_pretty(marker)?;
    let staged = directory.join(format!(
        ".rein-managed.tmp-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let written = (|| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&staged, directory.join(MARKER_FILE))
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&staged);
        return Err(error.into());
    }
    // The new marker is in place; only now does the pre-rename one go.
    match std::fs::remove_file(directory.join(rein_protocol::legacy::LEGACY_SKILL_MARKER_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Deletes a managed copy only if, once it is out of the harness's way, it is
/// still exactly `manifest`. The folder is renamed to a hidden sibling first
/// (atomic, and the harness no longer sees it), checked there, and deleted
/// only on a match; otherwise it is renamed back and `false` is returned so
/// the caller sets it aside. Without a manifest nothing is deleted.
pub fn delete_if_pristine(
    path: &Path,
    manifest: Option<&SkillManifest>,
) -> Result<bool, SkillError> {
    let Some(manifest) = manifest else {
        return Ok(false);
    };
    if is_link(path) || !is_pristine(path, manifest) {
        return Ok(false);
    }
    let parked = path.with_file_name(format!(".rein-old-{}", uuid::Uuid::now_v7().simple()));
    std::fs::rename(path, &parked)?;
    if is_pristine(&parked, manifest) {
        let Err(error) = std::fs::remove_dir_all(&parked) else {
            return Ok(true);
        };
        // Part of it may be gone; what is left goes back where the harness
        // reads it rather than hiding in a dot-folder. The inventory reads the
        // folder itself, so a copy that could not be put back shows as
        // missing, not installed.
        let restored = std::fs::rename(&parked, path);
        return Err(SkillError::Blocked {
            message: match restored {
                Ok(()) => format!("{} could not be fully removed: {error}", path.display()),
                Err(back) => format!(
                    "{} could not be removed ({error}) or put back ({back}); what is left is at {}",
                    path.display(),
                    parked.display()
                ),
            },
            hint: "Check the folder's permissions, then try again".to_owned(),
        });
    }
    match std::fs::rename(&parked, path) {
        Ok(()) => Ok(false),
        Err(error) => Err(SkillError::Blocked {
            message: format!(
                "{} changed while rein checked it ({error}); it is kept at {}",
                path.display(),
                parked.display()
            ),
            hint: "Move that folder back by hand; rein did not delete it".to_owned(),
        }),
    }
}

/// Why [`adopt_folder`] left a folder alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdoptOutcome {
    /// The marker was written (or the harness added to an existing one).
    Adopted,
    /// Another registry skill already owns the folder.
    OwnedByOther,
    /// The folder's files differ from the registry version.
    ContentDiffers,
    /// The folder is not where rein installs this skill for the harness
    /// (a project-scope folder, or a directory name that does not match the
    /// skill name), so later installs would not replace it.
    NotInstallPath,
    /// The folder is a link; rein never writes through one.
    Linked,
}

/// Takes ownership of a user-installed skill folder without touching its
/// files: when its content matches `version` and it sits where
/// [`install_bundle`] would put the skill, rein writes its marker so the copy
/// is updated by later versions and removed with the skill.
pub fn adopt_folder(
    root: &Path,
    directory: &Path,
    harness: HarnessKind,
    skill_id: &str,
    skill_name: &str,
    version: &str,
) -> Result<AdoptOutcome, SkillError> {
    if is_link(directory) || marker_is_link(directory) {
        return Ok(AdoptOutcome::Linked);
    }
    let expected = root.join(skill_dir_name(skill_name)?);
    if is_link(&expected) {
        return Ok(AdoptOutcome::Linked);
    }
    let same = match (
        std::fs::canonicalize(&expected),
        std::fs::canonicalize(directory),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    };
    if !same {
        return Ok(AdoptOutcome::NotInstallPath);
    }
    if let Some(mut marker) = read_marker(directory) {
        if marker.skill_id != skill_id {
            return Ok(AdoptOutcome::OwnedByOther);
        }
        if !marker.harnesses.contains(&harness) {
            marker.harnesses.push(harness);
            write_marker(directory, &marker)?;
        }
        return Ok(AdoptOutcome::Adopted);
    }
    let bundle = crate::model::read_bundle(directory)?;
    if bundle.version() != version {
        return Ok(AdoptOutcome::ContentDiffers);
    }
    write_marker(
        directory,
        &ManagedMarker {
            managed_by: MANAGED_BY.to_owned(),
            skill_id: skill_id.to_owned(),
            skill_name: bundle.manifest.name.clone(),
            version: version.to_owned(),
            harnesses: vec![harness],
            installed_at: Utc::now(),
        },
    )?;
    Ok(AdoptOutcome::Adopted)
}

/// Removes one harness's ownership of a managed copy.
///
/// When no harness owns the copy any more it is deleted only if it is a copy
/// rein can rebuild (its files are exactly `manifest`); otherwise rein's
/// marker is taken off and [`UninstalledCopy::retire`] names the folder for
/// the caller to stash. A link is never written through or deleted here.
pub fn uninstall_bundle(
    root: &Path,
    harness: HarnessKind,
    skill_id: &str,
    manifest: Option<&SkillManifest>,
) -> Result<UninstalledCopy, SkillError> {
    let installed = scan_root(root, harness)?;
    let Some(mut entry) = installed.into_iter().find(|entry| {
        entry
            .marker
            .as_ref()
            .is_some_and(|marker| marker.skill_id == skill_id)
    }) else {
        return Ok(UninstalledCopy {
            found: false,
            removed_directory: false,
            path: None,
            retire: None,
        });
    };
    let marker = entry.marker.take().expect("filtered to managed copies");
    let mut harnesses = marker.harnesses;
    harnesses.retain(|owner| *owner != harness);
    if is_link(&entry.path) {
        // A marker behind a link (from an older adopt) is left alone; the
        // link itself is the caller's to stash.
        return Ok(UninstalledCopy {
            found: true,
            removed_directory: false,
            retire: harnesses.is_empty().then(|| entry.path.clone()),
            path: Some(entry.path),
        });
    }
    if harnesses.is_empty() {
        if delete_if_pristine(&entry.path, manifest)? {
            return Ok(UninstalledCopy {
                found: true,
                removed_directory: true,
                path: Some(entry.path),
                retire: None,
            });
        }
        // Something rein did not put there: give the folder back to the
        // user unmarked and let the caller stash it.
        remove_marker(&entry.path)?;
        Ok(UninstalledCopy {
            found: true,
            removed_directory: false,
            retire: Some(entry.path.clone()),
            path: Some(entry.path),
        })
    } else {
        let marker = ManagedMarker {
            harnesses,
            ..marker
        };
        write_marker(&entry.path, &marker)?;
        Ok(UninstalledCopy {
            found: true,
            removed_directory: false,
            path: Some(entry.path),
            retire: None,
        })
    }
}

/// Removes rein's own marker files from a folder (never through a link).
pub fn remove_marker(directory: &Path) -> Result<(), SkillError> {
    if is_link(directory) {
        return Ok(());
    }
    for name in [MARKER_FILE, rein_protocol::legacy::LEGACY_SKILL_MARKER_FILE] {
        // A linked marker entry is not rein's file; it stays.
        if is_link(&directory.join(name)) {
            continue;
        }
        match std::fs::remove_file(directory.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Whether `directory` holds exactly the files of `manifest` (plus rein's
/// marker) and nothing else: no extra file, folder or link. Only such a copy
/// can be rebuilt from the registry, so only such a copy is ever deleted.
pub fn is_pristine(directory: &Path, manifest: &SkillManifest) -> bool {
    if is_link(directory) {
        return false;
    }
    let mut found = std::collections::BTreeMap::new();
    if collect_files(directory, Path::new(""), &mut found).is_err() {
        return false;
    }
    for marker in [MARKER_FILE, rein_protocol::legacy::LEGACY_SKILL_MARKER_FILE] {
        found.remove(marker);
    }
    let expected: std::collections::BTreeMap<String, (u64, String)> = manifest
        .files
        .iter()
        .map(|file| (file.path.clone(), (file.size, file.blake3.clone())))
        .collect();
    found == expected
}

fn collect_files(
    path: &Path,
    relative: &Path,
    out: &mut std::collections::BTreeMap<String, (u64, String)>,
) -> std::io::Result<()> {
    let mut empty = true;
    for entry in std::fs::read_dir(path)? {
        empty = false;
        let entry = entry?;
        let kind = entry.file_type()?;
        let child = relative.join(entry.file_name());
        if kind.is_dir() {
            collect_files(&entry.path(), &child, out)?;
        } else if kind.is_file() {
            let bytes = std::fs::read(entry.path())?;
            let key = child
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.insert(
                key,
                (
                    bytes.len() as u64,
                    blake3::hash(&bytes).to_hex().to_string(),
                ),
            );
        } else {
            return Err(std::io::Error::other("a link or special file"));
        }
    }
    // A bundle never creates an empty folder; one here was added by hand.
    if empty && !relative.as_os_str().is_empty() {
        return Err(std::io::Error::other("an empty folder"));
    }
    Ok(())
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Lists every skill directory under one harness root.
pub fn scan_root(root: &Path, harness: HarnessKind) -> Result<Vec<InstalledSkill>, SkillError> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(root)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        // `Path::is_dir` follows symlinks, unlike `DirEntry::file_type`: tools
        // such as `npx skills` link each skill folder in from `~/.agents/skills`,
        // and the harness reads the link like a folder. A broken link is skipped.
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".rein-tmp-")
            || name.starts_with(".rein-old-")
            || name.starts_with(rein_protocol::legacy::LEGACY_SKILL_STAGING_PREFIX)
            || !path.join(SKILL_FILE).is_file()
        {
            continue;
        }
        let marker = read_marker(&path);
        let version = marker
            .as_ref()
            .map(|marker| marker.version.clone())
            .or_else(|| {
                crate::model::read_bundle(&path)
                    .ok()
                    .map(|bundle| bundle.version())
            });
        found.push(InstalledSkill {
            path,
            harness,
            marker,
            version,
        });
    }
    Ok(found)
}

/// All managed skill ids under one root, regardless of harness.
pub fn managed_ids(root: &Path) -> BTreeSet<String> {
    scan_root(root, HarnessKind::ClaudeCode)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.marker.map(|marker| marker.skill_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SKILL_FILE, read_bundle};

    fn make_bundle(dir: &Path, name: &str, version_note: &str) -> SkillBundle {
        let root = dir.join(format!("source-{version_note}"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: Demo skill\n---\n\n{version_note}\n"),
        )
        .unwrap();
        read_bundle(&root).unwrap()
    }

    #[test]
    fn installs_copy_into_all_four_harness_roots() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let layouts = detect_layouts(home.path(), Some(workspace.path()));
        assert_eq!(layouts.len(), 4);
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        for layout in &layouts {
            let root = layout.user_root.as_ref().unwrap();
            let installed = install_bundle(root, layout.harness, "sk_1", &bundle, None).unwrap();
            assert!(installed.path.join(SKILL_FILE).is_file());
            let marker = read_marker(&installed.path).unwrap();
            assert_eq!(marker.skill_id, "sk_1");
            assert_eq!(marker.harnesses, vec![layout.harness]);
        }
    }

    #[test]
    fn never_overwrites_a_user_owned_directory() {
        let home = tempfile::tempdir().unwrap();
        let layout = &detect_layouts(home.path(), None)[0];
        let root = layout.user_root.as_ref().unwrap();
        let user = root.join("demo");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join(SKILL_FILE), "# mine\n").unwrap();

        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let error = install_bundle(root, layout.harness, "sk_1", &bundle, None).unwrap_err();
        assert!(matches!(error, SkillError::UserOwned { .. }));
        assert_eq!(
            std::fs::read_to_string(user.join(SKILL_FILE)).unwrap(),
            "# mine\n"
        );
    }

    #[test]
    fn a_shared_root_records_both_harnesses_and_uninstalls_one() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let first = install_bundle(root.path(), HarnessKind::Codex, "sk_1", &bundle, None).unwrap();
        let second =
            install_bundle(root.path(), HarnessKind::Antigravity, "sk_1", &bundle, None).unwrap();
        assert_eq!(first.path, second.path);
        let marker = read_marker(&first.path).unwrap();
        assert_eq!(
            marker.harnesses,
            vec![HarnessKind::Codex, HarnessKind::Antigravity]
        );

        let outcome = uninstall_bundle(
            root.path(),
            HarnessKind::Codex,
            "sk_1",
            Some(&bundle.manifest),
        )
        .unwrap();
        assert!(outcome.found);
        assert!(!outcome.removed_directory);
        let marker = read_marker(&first.path).unwrap();
        assert_eq!(marker.harnesses, vec![HarnessKind::Antigravity]);

        let outcome = uninstall_bundle(
            root.path(),
            HarnessKind::Antigravity,
            "sk_1",
            Some(&bundle.manifest),
        )
        .unwrap();
        assert!(outcome.removed_directory);
        assert!(!first.path.exists());
    }

    #[test]
    fn uninstall_refuses_a_user_owned_copy() {
        let root = tempfile::tempdir().unwrap();
        let user = root.path().join("demo");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join(SKILL_FILE), "# mine\n").unwrap();
        let outcome = uninstall_bundle(root.path(), HarnessKind::ClaudeCode, "sk_1", None).unwrap();
        assert!(!outcome.found);
        assert!(user.exists());
    }

    #[test]
    fn upgrading_keeps_the_marker_harness_list() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let one = make_bundle(source.path(), "demo", "one");
        let two = make_bundle(source.path(), "demo", "two");
        install_bundle(root.path(), HarnessKind::Codex, "sk_1", &one, None).unwrap();
        install_bundle(root.path(), HarnessKind::Antigravity, "sk_1", &one, None).unwrap();
        let installed = install_bundle(
            root.path(),
            HarnessKind::Codex,
            "sk_1",
            &two,
            Some(&one.manifest),
        )
        .unwrap();
        let marker = read_marker(&installed.path).unwrap();
        assert_eq!(marker.version, two.version());
        assert_eq!(
            marker.harnesses,
            vec![HarnessKind::Codex, HarnessKind::Antigravity]
        );
    }

    #[test]
    fn a_skill_installed_before_the_rename_stays_managed_and_moves_to_the_new_marker() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let one = make_bundle(source.path(), "demo", "one");
        let two = make_bundle(source.path(), "demo", "two");
        let installed =
            install_bundle(root.path(), HarnessKind::Codex, "sk_1", &one, None).unwrap();
        // Rewrite the copy the way a 1.x daemon left it.
        std::fs::rename(
            installed.path.join(MARKER_FILE),
            installed.path.join(".h4rn-managed"),
        )
        .unwrap();
        let marker = read_marker(&installed.path).expect("the legacy marker is read");
        assert_eq!(marker.skill_id, "sk_1");
        // The legacy marker does not count as a bundle file.
        assert_eq!(
            read_bundle(&installed.path).unwrap().version(),
            one.version()
        );

        let upgraded = install_bundle(
            root.path(),
            HarnessKind::Codex,
            "sk_1",
            &two,
            Some(&one.manifest),
        )
        .unwrap();
        assert!(upgraded.path.join(MARKER_FILE).is_file());
        assert!(!upgraded.path.join(".h4rn-managed").exists());
        assert_eq!(read_marker(&upgraded.path).unwrap().version, two.version());

        // Adding a harness to an unchanged legacy copy also replaces the marker.
        std::fs::rename(
            upgraded.path.join(MARKER_FILE),
            upgraded.path.join(".h4rn-managed"),
        )
        .unwrap();
        install_bundle(root.path(), HarnessKind::Antigravity, "sk_1", &two, None).unwrap();
        assert!(upgraded.path.join(MARKER_FILE).is_file());
        assert!(!upgraded.path.join(".h4rn-managed").exists());

        let outcome =
            uninstall_bundle(root.path(), HarnessKind::Codex, "sk_1", Some(&two.manifest)).unwrap();
        assert!(outcome.found);
    }

    // The rule: rein deletes only a copy it can rebuild. An adopted folder
    // that gained a .git (or any extra file) is handed back for stashing.
    #[test]
    fn a_copy_with_extra_files_is_retired_not_deleted() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let one = make_bundle(source.path(), "demo", "one");
        let two = make_bundle(source.path(), "demo", "two");
        let installed =
            install_bundle(root.path(), HarnessKind::Codex, "sk_1", &one, None).unwrap();
        std::fs::create_dir_all(installed.path.join(".git")).unwrap();
        std::fs::write(installed.path.join(".git").join("HEAD"), "x").unwrap();
        assert!(!is_pristine(&installed.path, &one.manifest));

        // An upgrade refuses to replace it.
        let error = install_bundle(
            root.path(),
            HarnessKind::Codex,
            "sk_1",
            &two,
            Some(&one.manifest),
        )
        .unwrap_err();
        assert!(matches!(error, SkillError::Retire { .. }));
        assert!(installed.path.join(".git").join("HEAD").is_file());

        // The last uninstall keeps the files, unmarked, for the caller.
        let outcome =
            uninstall_bundle(root.path(), HarnessKind::Codex, "sk_1", Some(&one.manifest)).unwrap();
        assert!(!outcome.removed_directory);
        assert_eq!(outcome.retire.as_deref(), Some(installed.path.as_path()));
        assert!(installed.path.join(".git").join("HEAD").is_file());
        assert!(read_marker(&installed.path).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_link() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("skills");
        let shared = home.path().join("shared").join("demo");
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        crate::model::write_bundle(&shared, &bundle).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&shared, root.join("demo")).unwrap();

        let adopted = adopt_folder(
            &root,
            &root.join("demo"),
            HarnessKind::ClaudeCode,
            "sk_1",
            "demo",
            &bundle.version(),
        )
        .unwrap();
        assert_eq!(adopted, AdoptOutcome::Linked);
        assert!(read_marker(&shared).is_none());
        let error =
            install_bundle(&root, HarnessKind::ClaudeCode, "sk_1", &bundle, None).unwrap_err();
        assert!(matches!(error, SkillError::UserOwned { .. }));
        assert!(read_marker(&shared).is_none());
        assert!(
            std::fs::symlink_metadata(root.join("demo"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    // P0 (round 2): a real folder whose `.rein-managed` is a link to someone
    // else's file. rein must not read it as its marker or write through it.
    #[cfg(unix)]
    #[test]
    fn a_linked_marker_is_never_read_or_written_through() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("skills");
        let folder = root.join("demo");
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        crate::model::write_bundle(&folder, &bundle).unwrap();
        let victim = home.path().join("victim.json");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, folder.join(MARKER_FILE)).unwrap();

        assert!(read_marker(&folder).is_none());
        let adopted = adopt_folder(
            &root,
            &folder,
            HarnessKind::ClaudeCode,
            "sk_1",
            "demo",
            &bundle.version(),
        )
        .unwrap();
        assert_eq!(adopted, AdoptOutcome::Linked);
        let error =
            install_bundle(&root, HarnessKind::ClaudeCode, "sk_1", &bundle, None).unwrap_err();
        assert!(matches!(error, SkillError::UserOwned { .. }));
        remove_marker(&folder).unwrap();
        assert!(
            std::fs::symlink_metadata(folder.join(MARKER_FILE))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        // A legacy-named linked marker is treated the same way.
        std::fs::remove_file(folder.join(MARKER_FILE)).unwrap();
        std::os::unix::fs::symlink(&victim, folder.join(".h4rn-managed")).unwrap();
        assert!(read_marker(&folder).is_none());
        assert!(matches!(
            write_marker(
                &folder,
                &ManagedMarker {
                    managed_by: MANAGED_BY.to_owned(),
                    skill_id: "sk_1".into(),
                    skill_name: "demo".into(),
                    version: bundle.version(),
                    harnesses: vec![HarnessKind::ClaudeCode],
                    installed_at: Utc::now(),
                }
            ),
            Err(SkillError::UserOwned { .. })
        ));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[test]
    fn a_marker_is_written_to_a_new_file_and_renamed_into_place() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let installed =
            install_bundle(root.path(), HarnessKind::Codex, "sk_1", &bundle, None).unwrap();
        install_bundle(root.path(), HarnessKind::Antigravity, "sk_1", &bundle, None).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(&installed.path)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
        assert_eq!(
            read_marker(&installed.path).unwrap().harnesses,
            vec![HarnessKind::Codex, HarnessKind::Antigravity]
        );
    }

    // An upgrade parks the old copy and deletes it only after re-checking it
    // there; a pristine copy is replaced, and nothing is left behind.
    #[test]
    fn an_upgrade_deletes_the_old_copy_only_after_parking_and_checking_it() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let one = make_bundle(source.path(), "demo", "one");
        let two = make_bundle(source.path(), "demo", "two");
        install_bundle(root.path(), HarnessKind::Codex, "sk_1", &one, None).unwrap();
        install_bundle(
            root.path(),
            HarnessKind::Codex,
            "sk_1",
            &two,
            Some(&one.manifest),
        )
        .unwrap();
        let names: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["demo".to_owned()]);
        assert!(!delete_if_pristine(&root.path().join("demo"), None).unwrap());
        assert!(root.path().join("demo").is_dir());
    }

    // A failed delete of the parked copy puts what is left back where it was,
    // so nothing hides in a `.rein-old-*` folder, and the caller gets an
    // error instead of a success.
    #[cfg(unix)]
    #[test]
    fn a_failed_delete_puts_the_parked_copy_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let src = source.path().join("bundle");
        std::fs::create_dir_all(src.join("refs")).unwrap();
        std::fs::write(src.join(SKILL_FILE), "---\nname: demo\n---\n").unwrap();
        std::fs::write(src.join("refs").join("a.md"), "a").unwrap();
        let bundle = read_bundle(&src).unwrap();
        let installed =
            install_bundle(root.path(), HarnessKind::Codex, "sk_1", &bundle, None).unwrap();
        // The subfolder's file cannot be unlinked.
        std::fs::set_permissions(
            installed.path.join("refs"),
            std::fs::Permissions::from_mode(0o500),
        )
        .unwrap();

        let result = delete_if_pristine(&installed.path, Some(&bundle.manifest));
        std::fs::set_permissions(
            installed.path.join("refs"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        assert!(matches!(result, Err(SkillError::Blocked { .. })));
        assert!(installed.path.join("refs").join("a.md").is_file());
        let parked: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".rein-old-")
            })
            .collect();
        assert!(parked.is_empty());
    }

    #[test]
    fn version_ids_keep_the_pre_rename_manifest_format() {
        // Changing the format would change every stored version id.
        assert_eq!(
            rein_protocol::legacy::LEGACY_SKILL_MANIFEST_FORMAT,
            "h4rn-skill-manifest-v1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_finds_symlinked_skill_folders_and_skips_broken_links() {
        let shared = tempfile::tempdir().unwrap();
        let linked = shared.path().join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(linked.join(SKILL_FILE), "---\nname: linked\n---\n").unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&linked, root.path().join("linked")).unwrap();
        std::os::unix::fs::symlink(shared.path().join("gone"), root.path().join("gone")).unwrap();

        let found = scan_root(root.path(), HarnessKind::ClaudeCode).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, root.path().join("linked"));
        assert!(found[0].version.is_some());
    }
}
