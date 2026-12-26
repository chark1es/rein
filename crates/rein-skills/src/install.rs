//! Harness skill folders and the file operations rein performs in them.
//!
//! Every harness reads a directory containing `SKILL.md`, but which parent
//! directories it reads differs. rein never guesses a path it has not
//! verified (ADR-034): the layouts below mirror the table in
//! `docs/skills.md`. Where a skill goes is decided by [`crate::placement`];
//! this module writes copies, makes links and removes only what rein can
//! rebuild. Since ADR-130 rein records what it placed in the registry instead
//! of a `.rein-managed` marker inside the folder; older markers are still
//! read so existing copies are recognised.

use std::collections::HashMap;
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
    /// (ADR-130).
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
        self.reads()
            .iter()
            .any(|candidate| same_dir(candidate, root))
    }
}

/// What an administrator's policy says about the harnesses on this computer.
/// The default says nothing, and detection stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HarnessAccess {
    /// The only harnesses that may run; `None` allows every one.
    pub allowed: Option<Vec<HarnessKind>>,
    /// The program each pinned harness runs, by absolute path.
    pub programs: HashMap<HarnessKind, PathBuf>,
}

impl HarnessAccess {
    /// Corrects `detected` in `layouts`: a denied harness is not here, and a
    /// pinned one is here only when its pinned program is, whatever `PATH`
    /// has. Looks at files; never starts one.
    pub fn apply(&self, layouts: &mut [SkillLayout]) {
        for layout in layouts {
            let denied = self
                .allowed
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&layout.harness));
            if denied {
                layout.detected = false;
            } else if let Some(program) = self.programs.get(&layout.harness) {
                layout.detected = is_program(program);
            }
        }
    }
}

/// Whether `path` is a file this computer could run.
fn is_program(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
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
/// Which user folders each harness reads (docs/skills.md, ADR-130):
/// - Claude Code: `~/.claude/skills` only;
/// - Codex: `$CODEX_HOME/skills` and `~/.agents/skills`;
/// - OpenCode: its own folder, `~/.claude/skills` and `~/.agents/skills`;
/// - Antigravity: `~/.gemini/config/skills` and `~/.agents/skills` (1.5.20+).
pub fn detect_layouts(home: &Path, workspace: Option<&Path>) -> Vec<SkillLayout> {
    layouts_for(home, workspace, true)
}

/// The four layouts rooted entirely at `home`, ignoring `$CLAUDE_CONFIG_DIR`,
/// `$CODEX_HOME` and the other overrides: a sandbox home (tests, a daemon
/// not pointed at the person's own folders) never reaches outside it. A
/// sandbox has no harnesses of its own to look for on `PATH`, so all four
/// count as present and it behaves the same on every machine.
pub fn sandbox_layouts(home: &Path) -> Vec<SkillLayout> {
    let mut layouts = layouts_for(home, None, false);
    for layout in &mut layouts {
        layout.detected = true;
    }
    layouts
}

fn layouts_for(home: &Path, workspace: Option<&Path>, env: bool) -> Vec<SkillLayout> {
    let from_env = |name: &str| if env { env_path(name) } else { None };
    let claude_user = from_env("CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| home.join(".claude"))
        .join("skills");
    let codex_user = from_env("CODEX_HOME")
        .unwrap_or_else(|| home.join(".codex"))
        .join("skills");
    let opencode_user = from_env("OPENCODE_CONFIG_DIR")
        .or_else(|| from_env("XDG_CONFIG_HOME").map(|dir| dir.join("opencode")))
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

/// A skill discovered in a harness directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledSkill {
    /// Directory that holds `SKILL.md`.
    pub path: PathBuf,
    /// Harness that owns the layout.
    pub harness: HarnessKind,
    /// Parsed legacy marker, when an older rein installed it.
    pub marker: Option<ManagedMarker>,
    /// Content version when it can be read.
    pub version: Option<String>,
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

/// Writes a fresh copy of `bundle` to `root/<dir>` (ADR-130). Refuses when
/// anything, even a broken link, is already there. No marker is written:
/// the registry records what rein placed.
pub fn write_copy(root: &Path, dir: &str, bundle: &SkillBundle) -> Result<PathBuf, SkillError> {
    std::fs::create_dir_all(root)?;
    let destination = root.join(dir);
    if std::fs::symlink_metadata(&destination).is_ok() {
        return Err(SkillError::UserOwned {
            path: destination.display().to_string(),
        });
    }
    let staging = root.join(format!(".rein-tmp-{}", uuid::Uuid::now_v7().simple()));
    let result = write_bundle(&staging, bundle).and_then(|()| {
        std::fs::rename(&staging, &destination)?;
        Ok(())
    });
    if result.is_err() && staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result.map(|()| destination)
}

/// Brings rein's copy at `path` to `bundle`. A copy already holding exactly
/// those files is left alone. Otherwise the copy must be exactly `previous`
/// (the version rein wrote); anything else holds edits rein cannot rebuild
/// and [`SkillError::Retire`] asks the caller to set it aside first.
pub fn rewrite_copy(
    path: &Path,
    bundle: &SkillBundle,
    previous: Option<&SkillManifest>,
) -> Result<(), SkillError> {
    if is_link(path) {
        return Err(SkillError::UserOwned {
            path: path.display().to_string(),
        });
    }
    if is_pristine(path, &bundle.manifest) {
        return Ok(());
    }
    let parent = path.parent().ok_or_else(|| SkillError::InvalidSkill {
        path: path.display().to_string(),
        reason: "the folder has no parent".to_owned(),
    })?;
    let staging = parent.join(format!(".rein-tmp-{}", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        write_bundle(&staging, bundle)?;
        if !delete_if_pristine(path, previous)? {
            return Err(SkillError::Retire {
                path: path.display().to_string(),
            });
        }
        std::fs::rename(&staging, path)?;
        Ok(())
    })();
    if result.is_err() && staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// Makes a folder link at `at` pointing to `target`, the way the `skills`
/// CLI does: relative on Unix (`../../.agents/skills/<name>`), absolute on
/// Windows, where a directory link needs Developer Mode or an elevated
/// process.
pub fn make_link(target: &Path, at: &Path) -> std::io::Result<()> {
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        let relative = at
            .parent()
            .and_then(|parent| relative_path(parent, target))
            .unwrap_or_else(|| target.to_path_buf());
        std::os::unix::fs::symlink(relative, at)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, at)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, at);
        Err(std::io::Error::other("links are not supported here"))
    }
}

/// `to` relative to the directory `from`, when both are absolute and share
/// a prefix.
#[cfg_attr(not(unix), allow(dead_code))]
fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    if !from.is_absolute() || !to.is_absolute() {
        return None;
    }
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to[common..] {
        out.push(part.as_os_str());
    }
    Some(out)
}

/// Removes a link (never its target).
pub fn remove_link(path: &Path) -> std::io::Result<()> {
    if !is_link(path) {
        return Err(std::io::Error::other(format!(
            "{} is not a link",
            path.display()
        )));
    }
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

/// Whether this process can make folder links under `dir` (on Windows a
/// directory link needs Developer Mode or an elevated process).
pub fn links_work(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let target = dir.join(format!(
        ".rein-link-target-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let link = dir.join(format!(
        ".rein-link-probe-{}",
        uuid::Uuid::now_v7().simple()
    ));
    if std::fs::create_dir(&target).is_err() {
        return false;
    }
    let works = make_link(&target, &link).is_ok() && link.is_dir();
    let _ = remove_link(&link);
    let _ = std::fs::remove_dir(&target);
    works
}

/// Writes a legacy `.rein-managed` marker (tests simulate copies an older
/// rein installed).
#[cfg(test)]
pub(crate) fn write_marker(directory: &Path, marker: &ManagedMarker) -> Result<(), SkillError> {
    if is_link(directory) || marker_is_link(directory) {
        return Err(SkillError::UserOwned {
            path: directory.display().to_string(),
        });
    }
    std::fs::write(
        directory.join(MARKER_FILE),
        serde_json::to_vec_pretty(marker)?,
    )?;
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
    /// rein may record the folder as its copy.
    Adopted,
    /// Another registry skill already owns the folder.
    OwnedByOther,
    /// The folder's files differ from the registry version.
    ContentDiffers,
    /// The folder is not where rein places this skill for the harness
    /// (a project-scope folder, or a directory name that does not match the
    /// skill name), so later updates would not reach it.
    NotInstallPath,
    /// The folder is a link; rein never writes through one.
    Linked,
}

/// Whether rein may take a user-installed skill folder over as its own copy
/// without touching its files: it must be a plain folder where rein places
/// the skill, holding exactly `version`. Nothing is written (ADR-130: the
/// registry records the placement, not a marker in the folder).
pub fn adopt_folder(
    root: &Path,
    directory: &Path,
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
    if !same_dir(&expected, directory) {
        return Ok(AdoptOutcome::NotInstallPath);
    }
    if let Some(marker) = read_marker(directory)
        && marker.skill_id != skill_id
    {
        return Ok(AdoptOutcome::OwnedByOther);
    }
    let bundle = crate::model::read_bundle(directory)?;
    if bundle.version() != version {
        return Ok(AdoptOutcome::ContentDiffers);
    }
    Ok(AdoptOutcome::Adopted)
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
/// The executable bit counts, as it does in the version: a copy differing
/// only in it is not that version. Where files carry no such bit (Windows)
/// it is not compared.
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
    let expected: std::collections::BTreeMap<String, (u64, String, bool)> = manifest
        .files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                (
                    file.size,
                    file.blake3.clone(),
                    cfg!(unix) && file.executable,
                ),
            )
        })
        .collect();
    found == expected
}

fn collect_files(
    path: &Path,
    relative: &Path,
    out: &mut std::collections::BTreeMap<String, (u64, String, bool)>,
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
                    crate::model::is_executable(&entry.metadata()?),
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

pub(crate) fn is_link(path: &Path) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::read_bundle;

    fn make_bundle(dir: &Path, name: &str, note: &str) -> SkillBundle {
        let root = dir.join(format!("source-{note}"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: Demo skill\n---\n\n{note}\n"),
        )
        .unwrap();
        read_bundle(&root).unwrap()
    }

    fn detected(access: &HarnessAccess, before: bool) -> Vec<HarnessKind> {
        let mut layouts = sandbox_layouts(Path::new("/home/me"));
        for layout in &mut layouts {
            layout.detected = before;
        }
        access.apply(&mut layouts);
        layouts
            .iter()
            .filter(|layout| layout.detected)
            .map(|layout| layout.harness)
            .collect()
    }

    #[test]
    fn without_a_policy_detection_stays_as_it_was() {
        assert_eq!(detected(&HarnessAccess::default(), true).len(), 4);
        assert!(detected(&HarnessAccess::default(), false).is_empty());
    }

    #[test]
    fn a_pinned_program_counts_by_its_pin_alone() {
        let dir = tempfile::tempdir().unwrap();
        // Never started: this one could not run at all.
        let program = dir.path().join("vendor-build.exe");
        std::fs::write(&program, "not a program").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let pin = |path: PathBuf| HarnessAccess {
            allowed: None,
            programs: HashMap::from([(HarnessKind::Codex, path)]),
        };
        // Off PATH, and still found.
        assert_eq!(detected(&pin(program), false), vec![HarnessKind::Codex]);
        // Gone, or a folder: a copy found elsewhere does not stand in for it.
        for missing in [dir.path().join("gone"), dir.path().to_path_buf()] {
            assert!(!detected(&pin(missing), true).contains(&HarnessKind::Codex));
        }
        #[cfg(unix)]
        {
            let plain = dir.path().join("plain");
            std::fs::write(&plain, "text").unwrap();
            assert!(!detected(&pin(plain), true).contains(&HarnessKind::Codex));
        }
    }

    #[test]
    fn a_denied_harness_is_not_detected() {
        let access = HarnessAccess {
            allowed: Some(vec![HarnessKind::Codex, HarnessKind::Acp]),
            programs: HashMap::new(),
        };
        assert_eq!(detected(&access, true), vec![HarnessKind::Codex]);
        assert!(detected(&access, false).is_empty());
    }

    #[test]
    fn a_copy_never_lands_on_something_already_there() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let user = root.path().join("demo");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join(SKILL_FILE), "# mine\n").unwrap();
        assert!(matches!(
            write_copy(root.path(), "demo", &bundle),
            Err(SkillError::UserOwned { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(user.join(SKILL_FILE)).unwrap(),
            "# mine\n"
        );
        let fresh = write_copy(root.path(), "other", &bundle).unwrap();
        assert!(is_pristine(&fresh, &bundle.manifest));
        // No marker is written any more.
        assert!(read_marker(&fresh).is_none());
    }

    #[test]
    fn a_rewrite_replaces_only_a_copy_rein_can_rebuild() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let one = make_bundle(source.path(), "demo", "one");
        let two = make_bundle(source.path(), "demo", "two");
        let path = write_copy(root.path(), "demo", &one).unwrap();
        rewrite_copy(&path, &two, Some(&one.manifest)).unwrap();
        assert!(is_pristine(&path, &two.manifest));
        let names: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["demo".to_owned()]);

        // Someone added a file: rein cannot rebuild it, so it is not replaced.
        std::fs::write(path.join("notes.md"), "mine").unwrap();
        assert!(matches!(
            rewrite_copy(&path, &one, Some(&two.manifest)),
            Err(SkillError::Retire { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(path.join("notes.md")).unwrap(),
            "mine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_relative_like_the_skills_cli_makes_them() {
        let home = tempfile::tempdir().unwrap();
        let shared = home.path().join(".agents/skills/demo");
        std::fs::create_dir_all(&shared).unwrap();
        let at = home.path().join(".claude/skills/demo");
        make_link(&shared, &at).unwrap();
        assert_eq!(
            std::fs::read_link(&at).unwrap(),
            PathBuf::from("../../.agents/skills/demo")
        );
        assert!(at.is_dir());
        assert!(links_work(&home.path().join("probe")));
        remove_link(&at).unwrap();
        assert!(shared.is_dir(), "the target is untouched");
        assert!(
            remove_link(&shared).is_err(),
            "a folder is never removed as a link"
        );
    }

    #[test]
    fn a_legacy_marker_is_still_read() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let path = write_copy(root.path(), "demo", &bundle).unwrap();
        std::fs::write(
            path.join(".h4rn-managed"),
            serde_json::to_vec(&ManagedMarker {
                managed_by: MANAGED_BY.to_owned(),
                skill_id: "sk_1".into(),
                skill_name: "demo".into(),
                version: bundle.version(),
                harnesses: vec![HarnessKind::Codex],
                installed_at: Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(read_marker(&path).unwrap().skill_id, "sk_1");
        assert!(is_pristine(&path, &bundle.manifest));
        remove_marker(&path).unwrap();
        assert!(read_marker(&path).is_none());
    }

    // The executable bit is part of the version, so a copy differing only
    // in it is not that version: rewriting it must not be skipped.
    #[cfg(unix)]
    #[test]
    fn the_executable_bit_counts_for_a_pristine_copy() {
        use std::os::unix::fs::PermissionsExt as _;
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        let root = source.path().join("source-one");
        std::fs::set_permissions(
            root.join(SKILL_FILE),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let executable = read_bundle(&root).unwrap();
        assert_ne!(executable.version(), bundle.version());
        let copy = tempfile::tempdir().unwrap();
        let path = copy.path().join("demo");
        crate::model::write_bundle(&path, &bundle).unwrap();
        assert!(is_pristine(&path, &bundle.manifest));
        assert!(!is_pristine(&path, &executable.manifest));
        rewrite_copy(&path, &executable, Some(&bundle.manifest)).unwrap();
        assert_eq!(read_bundle(&path).unwrap().version(), executable.version());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_marker_is_never_read_or_removed_through() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("skills").join("demo");
        let source = tempfile::tempdir().unwrap();
        let bundle = make_bundle(source.path(), "demo", "one");
        crate::model::write_bundle(&folder, &bundle).unwrap();
        let victim = home.path().join("victim.json");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, folder.join(MARKER_FILE)).unwrap();
        assert!(read_marker(&folder).is_none());
        remove_marker(&folder).unwrap();
        assert!(is_link(&folder.join(MARKER_FILE)));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(
            adopt_folder(
                &home.path().join("skills"),
                &folder,
                "sk_1",
                "demo",
                &bundle.version()
            )
            .unwrap(),
            AdoptOutcome::Linked
        );
    }

    #[test]
    fn version_ids_keep_the_pre_rename_manifest_format() {
        assert_eq!(
            rein_protocol::legacy::LEGACY_SKILL_MANIFEST_FORMAT,
            "h4rn-skill-manifest-v1"
        );
    }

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
        let path = write_copy(root.path(), "demo", &bundle).unwrap();
        std::fs::set_permissions(path.join("refs"), std::fs::Permissions::from_mode(0o500))
            .unwrap();
        let result = delete_if_pristine(&path, Some(&bundle.manifest));
        std::fs::set_permissions(path.join("refs"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        assert!(matches!(result, Err(SkillError::Blocked { .. })));
        assert!(path.join("refs").join("a.md").is_file());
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
