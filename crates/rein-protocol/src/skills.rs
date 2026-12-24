//! Skills: bundles, registry views, import, diff and cross-machine sync.
//!
//! A skill is a directory with a `SKILL.md` entry point plus optional
//! references, scripts and assets (ADR-034). The daemon owns one registry per
//! user, installs each skill into the harness directories the user chooses and
//! keeps a content-addressed copy so the same version can be synced between
//! machines. The wire types here are shared by the daemon WebSocket, the
//! `rein-connect` sync endpoints and the generated TypeScript bindings.
//!
//! File contents cross the wire as standard base64 without padding. Skill
//! bundles are small (documents and scripts, not media); the daemon enforces a
//! per-bundle cap before it builds a frame.

use std::collections::BTreeMap;

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::HarnessKind;

/// One file in a skill manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillFile {
    /// Bundle-relative path with forward slashes.
    pub path: String,
    /// Size in bytes.
    #[ts(type = "number")]
    pub size: u64,
    /// Lowercase hex BLAKE3 digest of the file bytes.
    pub blake3: String,
    /// Whether the executable bit was set in the source.
    pub executable: bool,
}

/// The canonical, machine-independent description of one skill version.
///
/// The version id is the BLAKE3 digest of a canonical JSON encoding of this
/// struct, so two machines that import the same directory agree on the version
/// without exchanging timestamps or absolute paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillManifest {
    /// Frontmatter `name`, or the directory name when absent.
    pub name: String,
    /// Frontmatter `description`.
    pub description: String,
    /// Total size of every file in the bundle.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Every file, sorted by `path`.
    pub files: Vec<SkillFile>,
}

/// One file's bytes in a bundle payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillBundleFile {
    /// Bundle-relative path with forward slashes.
    pub path: String,
    /// Standard base64 (no padding) file contents.
    pub content: String,
}

/// Where a skill version came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SkillSource {
    /// A directory on the daemon host.
    LocalFolder {
        /// Absolute path that was read.
        path: String,
    },
    /// A git repository pinned to one commit.
    Git {
        /// Clone or fetch URL.
        url: String,
        /// Full commit id that was checked out.
        commit: String,
        /// Subdirectory inside the repository, when the skill is not the root.
        subdir: Option<String>,
    },
    /// A skill discovered in a harness's own directory.
    HarnessDir {
        /// Harness that owned the directory.
        harness: HarnessKind,
        /// Absolute path that was imported.
        path: String,
    },
    /// A skill installed with the `skills` CLI (skills.sh, `npx skills add`),
    /// recorded from its lock file (ADR-130).
    SkillsSh {
        /// The package the CLI installed from, e.g. `vercel-labs/agent-skills`.
        package: String,
        /// The skill's name inside the package.
        skill: String,
        /// Path of `SKILL.md` inside the package, from the lock file.
        #[serde(default)]
        skill_path: Option<String>,
    },
    /// A version pulled from rein-connect.
    Connect {
        /// Skill id on the synced registry.
        skill_id: String,
        /// Version that was applied.
        version: String,
    },
}

/// The install state of one skill for one harness on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillInstallState {
    /// Harness the state describes.
    pub harness: HarnessKind,
    /// Whether the harness currently sees the skill.
    pub installed: bool,
    /// Whether the installed copy is owned by rein.
    ///
    /// A user-owned skill with the same name is never overwritten or removed.
    pub managed: bool,
    /// Enabled flag recorded in the registry.
    pub enabled: bool,
    /// Installed version, when the copy is managed or readable.
    pub version: Option<String>,
    /// Absolute directory the harness reads, when installed.
    pub path: Option<String>,
    /// Where the harness reads the skill from (ADR-130). `None` when it does
    /// not see it.
    #[serde(default)]
    pub from: Option<SkillPlace>,
    /// How many different folders this harness loads the skill from. More
    /// than one is a duplicate (see [`SkillInventory::duplicates`]).
    #[serde(default)]
    #[ts(type = "number")]
    pub seen: u32,
    /// rein wanted a link here but this computer cannot make one (on Windows
    /// a link needs Developer Mode), so it placed a copy instead.
    #[serde(default)]
    pub copy_fallback: bool,
}

/// What kind of folder a harness reads a skill from (ADR-130).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillPlaceKind {
    /// The shared `~/.agents/skills` folder several harnesses read.
    Shared,
    /// A link to the shared folder.
    Link,
    /// A copy of the skill's files.
    Copy,
    /// Any other folder.
    Folder,
}

/// Who put a skill folder where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillPlaceOwner {
    /// rein placed it and may update or remove it.
    Rein,
    /// The `skills` CLI (`npx skills add`) installed it.
    SkillsSh,
    /// Someone else: the person, or another tool.
    Other,
}

/// One folder a skill is loaded from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillPlace {
    /// Absolute path of the folder (or link) in a harness skill directory.
    pub path: String,
    /// Kind of folder.
    pub kind: SkillPlaceKind,
    /// Who put it there.
    pub owner: SkillPlaceOwner,
    /// Content version, when it could be read.
    pub version: Option<String>,
    /// When `SKILL.md` last changed.
    #[serde(default)]
    pub modified_at: Option<DateTime<Utc>>,
    /// Detected harnesses that read this folder.
    #[serde(default)]
    pub harnesses: Vec<HarnessKind>,
}

/// One skill name that a harness loads from more than one folder (ADR-130).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillDuplicate {
    /// The skill name both folders declare.
    pub name: String,
    /// Registry id, when the name is in rein.
    pub skill_id: Option<String>,
    /// Harnesses that load it more than once.
    pub harnesses: Vec<HarnessKind>,
    /// Every folder involved, the recommended one first.
    pub places: Vec<SkillPlace>,
    /// Whether every folder holds the same version.
    pub same_version: bool,
}

/// Registry skills whose files are the same under different names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillTwin {
    /// Registry ids, sorted by name.
    pub skill_ids: Vec<String>,
    /// Their names, in the same order.
    pub names: Vec<String>,
}

/// A skill offered by a skills.sh package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillPackageEntry {
    /// Skill name.
    pub name: String,
    /// Its description.
    pub description: String,
}

/// What added a skills.sh package.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillPackageTool {
    /// The `skills` CLI through `npx`.
    Npx,
    /// rein's own git download, used when Node.js is missing.
    Git,
}

/// One harness and the directories rein would use for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillHarnessAvailability {
    /// Harness.
    pub harness: HarnessKind,
    /// Whether the harness executable was detected on the host.
    pub detected: bool,
    /// User-scope skill directory, when the harness has one.
    pub user_root: Option<String>,
    /// Project-scope skill directory, when the harness has one.
    pub project_root: Option<String>,
    /// Harnesses whose user skill folder this one also reads: a skill
    /// selected for them is visible to this harness too.
    #[serde(default)]
    pub also_reads: Vec<HarnessKind>,
    /// Every user-scope folder this harness loads skills from, its own first
    /// (ADR-130).
    #[serde(default)]
    pub reads: Vec<String>,
}

/// One skill row in the inventory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSummary {
    /// Stable registry id (derived from the first version, never reused).
    pub id: String,
    /// Frontmatter name.
    pub name: String,
    /// Frontmatter description.
    pub description: String,
    /// Current version hash.
    pub version: String,
    /// Where the current version came from.
    pub source: SkillSource,
    /// Total bundle size.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// When the registry row last changed.
    pub updated_at: DateTime<Utc>,
    /// Per-harness install and enablement state.
    pub installs: Vec<SkillInstallState>,
    /// Number of unresolved conflicts for this skill.
    #[ts(type = "number")]
    pub conflicts: u32,
    /// The package the `skills` CLI installed it from, read from its lock
    /// file (`vercel-labs/agent-skills`), whatever source rein recorded.
    #[serde(default)]
    pub skills_sh: Option<String>,
}

/// Everything the Skills screen needs in one response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillInventory {
    /// Registry rows, sorted by name.
    pub skills: Vec<SkillSummary>,
    /// Harness directories and detection state.
    pub harnesses: Vec<SkillHarnessAvailability>,
    /// The daemon's current sync status, so a client opening the screen sees
    /// whether this computer is signed in to rein-connect without running a
    /// sync. `None` from a daemon that predates the field.
    #[serde(default)]
    pub sync: Option<SkillSyncStatus>,
    /// Whether rein manages the harness skill directories on this machine:
    /// each harness sees exactly the skills selected for it (ADR-076).
    /// Always false while [`Self::managed_labs`] is off.
    #[serde(default)]
    pub managed: bool,
    /// Whether Settings → Labs → **Manage skill folders with rein** is on for
    /// this machine. Off by default; while it is off the daemon offers no
    /// managed mode, runs no sweep and refuses `SkillsSetManaged`.
    #[serde(default)]
    pub managed_labs: bool,
    /// Skills rein moved out of a harness directory. They can be restored,
    /// brought into rein or deleted.
    #[serde(default)]
    pub disabled: Vec<SkillDisabledEntry>,
    /// The shared folder several harnesses read (`~/.agents/skills`).
    #[serde(default)]
    pub shared_root: Option<String>,
    /// Whether rein can make folder links on this computer. Without them
    /// Claude Code gets a copy instead of a link to the shared folder.
    #[serde(default)]
    pub links: bool,
    /// Skills a harness loads from more than one folder.
    #[serde(default)]
    pub duplicates: Vec<SkillDuplicate>,
    /// Registry skills with identical files under different names.
    #[serde(default)]
    pub twins: Vec<SkillTwin>,
}

/// A skill folder rein moved out of a harness directory (ADR-076).
///
/// The files are kept under the daemon's data directory, so disabling is
/// reversible; only [`SkillDisabledAction::Delete`] removes them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillDisabledEntry {
    /// Stable id for [`SkillDisabledAction`] requests.
    pub id: String,
    /// Frontmatter name, or the folder name when `SKILL.md` was unreadable.
    pub name: String,
    /// Frontmatter description.
    pub description: String,
    /// Harnesses that read the folder it came from.
    pub harnesses: Vec<HarnessKind>,
    /// Where it was; a restore puts it back here.
    pub original_path: String,
    /// Whether it was a symbolic link (only the link was moved).
    pub link: bool,
    /// When rein moved it.
    pub disabled_at: DateTime<Utc>,
    /// The registry name it was brought in as. The original stays set aside
    /// until it is deleted.
    #[serde(default)]
    pub imported_as: Option<String>,
    /// The copy is complete, but rein could not fully remove the original:
    /// what is left of it is still at `original_path`.
    #[serde(default)]
    pub original_incomplete: bool,
}

/// What to do with one disabled skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillDisabledAction {
    /// Move it back where it was. Refused while managed mode is on.
    Restore,
    /// Add it to the registry and install it for the harnesses it came from.
    Import,
    /// Delete the files for good.
    Delete,
}

/// How a skill rein does not manage relates to the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillForeignKind {
    /// No registry skill has this name: it can be brought into rein.
    New,
    /// The registry has this exact version: rein takes the folder over.
    InRegistry,
    /// The registry has a different version under this name.
    Conflict,
}

/// A skill folder in a harness directory that rein does not manage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillForeignEntry {
    /// Review id covering the path and its tree digest (everything in the
    /// folder, `.git`, dotfiles and links included, links not followed), so a
    /// choice never applies to a folder that changed after the review.
    pub id: String,
    /// Frontmatter name, or the folder name when `SKILL.md` was unreadable.
    pub name: String,
    /// Frontmatter description.
    pub description: String,
    /// Content version, when the folder could be read.
    pub version: Option<String>,
    /// Absolute folder path.
    pub path: String,
    /// Harnesses that read this folder.
    pub harnesses: Vec<HarnessKind>,
    /// Whether the folder is a symbolic link.
    pub link: bool,
    /// How it relates to the registry.
    pub kind: SkillForeignKind,
    /// For [`SkillForeignKind::InRegistry`]: rein can keep this folder as it
    /// is. When false (another folder name, or a link), keeping the skill
    /// means setting this folder aside and installing rein's own copy.
    #[serde(default)]
    pub in_place: bool,
    /// Another folder in the review has a different version under the same
    /// name; bringing in both makes a conflict to settle.
    #[serde(default)]
    pub clash: bool,
}

/// What turning managed mode on does with one folder in the review.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillManagedAction {
    /// Add it to the registry ([`SkillForeignKind::New`] only).
    Import,
    /// Keep the skill the registry already has ([`SkillForeignKind::InRegistry`]).
    Keep,
    /// Set the folder aside, reversibly. The default for anything not chosen.
    Disable,
    /// Delete the folder, only if it is still exactly what was reviewed.
    Remove,
}

/// One per-folder choice from the managed-mode review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillManagedChoice {
    /// [`SkillForeignEntry::id`].
    pub id: String,
    /// What to do.
    pub action: SkillManagedAction,
}

/// What turning managed mode on would do to the harness directories.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillManagedPreview {
    /// Every skill folder rein does not manage yet, sorted by name.
    pub foreign: Vec<SkillForeignEntry>,
}

/// A skill plus its full manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillDetail {
    /// Registry row.
    pub summary: SkillSummary,
    /// Canonical manifest of the current version.
    pub manifest: SkillManifest,
}

/// How one file changed between two versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillFileChange {
    /// Present only in the newer version.
    Added,
    /// Present only in the older version.
    Removed,
    /// Present in both with different bytes.
    Modified,
}

/// One changed file in a version diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillDiffFile {
    /// Bundle-relative path.
    pub path: String,
    /// Change kind.
    pub change: SkillFileChange,
    /// Digest in the older version, when present.
    pub old_blake3: Option<String>,
    /// Digest in the newer version, when present.
    pub new_blake3: Option<String>,
    /// Size in the older version, when present.
    #[ts(type = "number | null")]
    pub old_size: Option<u64>,
    /// Size in the newer version, when present.
    #[ts(type = "number | null")]
    pub new_size: Option<u64>,
}

/// A diff between two versions of one skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillDiff {
    /// Registry id.
    pub skill_id: String,
    /// Older version, or `None` when the skill is new locally.
    pub from_version: Option<String>,
    /// Newer version.
    pub to_version: String,
    /// Changed files, sorted by path.
    pub files: Vec<SkillDiffFile>,
}

/// An unresolved content conflict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillConflict {
    /// Conflict id.
    pub id: String,
    /// Registry id of the existing skill.
    pub skill_id: String,
    /// Skill name both sides claim.
    pub name: String,
    /// Version already in the registry, when any.
    pub local_version: Option<String>,
    /// Version that could not be applied.
    pub remote_version: String,
    /// Human-readable reason.
    pub reason: String,
    /// When it was detected.
    pub detected_at: DateTime<Utc>,
}

/// How the user wants a conflict settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillConflictResolution {
    /// Discard the incoming version and keep the registry copy.
    KeepLocal,
    /// Replace the registry copy with the incoming version.
    KeepRemote,
    /// Rename the incoming version and keep both.
    KeepBoth,
}

/// One skill discovered in a harness directory during an import scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillImportCandidate {
    /// Stable candidate id (content hash plus source path).
    pub id: String,
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Content version that would be imported.
    pub version: String,
    /// Absolute source directory.
    pub source_path: String,
    /// Harness that owns the source directory.
    pub harness: HarnessKind,
    /// `Some(reason)` when importing would conflict with the registry.
    pub conflict: Option<String>,
    /// Whether an identical version is already in the registry.
    pub duplicate: bool,
    /// Whether rein already manages this folder (it carries the
    /// `.rein-managed` marker). Unmanaged folders can be adopted on import so
    /// sync keeps them current.
    #[serde(default)]
    pub managed: bool,
}

/// Preview of one import scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillImportPreview {
    /// Importable skills.
    pub candidates: Vec<SkillImportCandidate>,
    /// Number of candidates that would conflict.
    #[ts(type = "number")]
    pub conflicts: u32,
    /// Number that are already present at the same version.
    #[ts(type = "number")]
    pub duplicates: u32,
}

/// Overall sync state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SkillSyncState {
    /// No sync has run in this daemon process.
    Idle,
    /// A sync is running.
    Syncing,
    /// The last sync finished cleanly.
    Synced,
    /// The last sync was refused by the secret scanner.
    Blocked,
    /// Connect was not reachable.
    Offline,
    /// This computer's daemon has no rein-connect session, so nothing syncs.
    /// Signing in to the app does not sign the daemon in.
    SignedOut,
    /// The account's "Sync skills and MCP servers" switch is off (ADR-135):
    /// nothing is pushed or pulled, and the copies already here stay.
    Off,
}

/// Result of the latest sync, also emitted as a transient event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncStatus {
    /// Overall state.
    pub state: SkillSyncState,
    /// When the last successful sync finished.
    pub last_sync: Option<DateTime<Utc>>,
    /// Entries accepted by the server.
    #[ts(type = "number")]
    pub pushed: u32,
    /// Entries applied from the server.
    #[ts(type = "number")]
    pub pulled: u32,
    /// Unresolved conflicts known after the sync.
    #[ts(type = "number")]
    pub conflicts: u32,
    /// Cursor for the next incremental pull.
    pub etag: Option<String>,
    /// What happened, for the UI.
    pub message: Option<String>,
    /// What to do about it.
    pub hint: Option<String>,
    /// Every skill the secret scanner kept on this machine, each with what
    /// to fix (ADR-135). `message` and `hint` name the first one only, for
    /// older apps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<SkillSyncBlocked>>", optional)]
    pub blocked: Vec<SkillSyncBlocked>,
}

/// One skill the secret scanner kept on this machine (ADR-135).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncBlocked {
    /// The skill's name.
    pub name: String,
    /// The file and line to fix.
    pub hint: Option<String>,
}

/// A Lamport-style version vector keyed by machine id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillVersionVector {
    /// Per-machine counters.
    pub clocks: BTreeMap<String, i64>,
}

impl SkillVersionVector {
    /// Whether `self` strictly dominates `other`.
    pub fn dominates(&self, other: &Self) -> bool {
        let mut strictly_greater = false;
        for (machine, clock) in &other.clocks {
            match self.clocks.get(machine) {
                Some(ours) if ours > clock => strictly_greater = true,
                Some(ours) if ours == clock => {}
                _ => return false,
            }
        }
        for machine in self.clocks.keys() {
            if !other.clocks.contains_key(machine) {
                strictly_greater = true;
            }
        }
        strictly_greater
    }

    /// Whether neither side dominates the other.
    pub fn concurrent(&self, other: &Self) -> bool {
        !self.dominates(other) && !other.dominates(self)
    }
}

/// One registry entry exchanged with connect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncEntry {
    /// Registry id.
    pub skill_id: String,
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Content version.
    pub version: String,
    /// Canonical manifest.
    pub manifest: SkillManifest,
    /// File bytes.
    pub files: Vec<SkillBundleFile>,
    /// Version vector at the sender.
    pub vector: SkillVersionVector,
    /// Sender's wall clock; last-writer-wins tie breaker.
    pub updated_at: DateTime<Utc>,
    /// Tombstone for a removed skill.
    pub deleted: bool,
    /// ETag the sender believes is current, when updating.
    pub expected_etag: Option<String>,
    /// The skill's on/off choice, shared by every machine (ADR-135). Absent
    /// when nobody has switched the skill yet, and from older daemons and
    /// relays; a relay keeps the choice it has when an entry without one
    /// arrives, so an older daemon never wipes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub enabled: Option<SkillEnablement>,
}

/// Which harnesses one skill is on for, across every machine (ADR-135).
///
/// Keyed by harness slug ([`crate::HarnessKind::slug`]), not by machine, so a
/// choice made on one computer applies on the others. A harness a machine
/// does not have is remembered there and not placed; a harness missing from
/// the map keeps that machine's own default. Strings rather than the enum,
/// so a harness a newer rein adds does not make an older one drop the entry.
///
/// Each harness carries its own time and is decided on its own
/// ([`Self::merge`]): two machines switching different harnesses of one
/// skill at once both keep their change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillEnablement {
    /// Each harness slug's choice and when it was made.
    pub harnesses: BTreeMap<String, SkillHarnessChoice>,
}

/// One harness's on/off choice for one skill (ADR-135).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillHarnessChoice {
    /// On or off.
    pub on: bool,
    /// When the person made it; the latest choice wins.
    pub updated_at: DateTime<Utc>,
}

impl SkillEnablement {
    /// The choice for one harness slug, when someone made one.
    pub fn on_for(&self, slug: &str) -> Option<bool> {
        self.harnesses.get(slug).map(|choice| choice.on)
    }

    /// When the latest of the choices was made.
    pub fn latest(&self) -> Option<DateTime<Utc>> {
        self.harnesses
            .values()
            .map(|choice| choice.updated_at)
            .max()
    }

    /// Takes `incoming`'s choice for every harness where it is at least as
    /// new as the one here, and keeps the rest. A tie goes to `incoming`, the
    /// way content does (the relay takes the push, a daemon takes the pull),
    /// so every copy ends up with the relay's choice. Returns whether
    /// anything here changed.
    pub fn merge(&mut self, incoming: &Self) -> bool {
        let mut changed = false;
        for (slug, theirs) in &incoming.harnesses {
            match self.harnesses.get(slug) {
                Some(ours) if ours.updated_at > theirs.updated_at || ours == theirs => {}
                _ => {
                    self.harnesses.insert(slug.clone(), *theirs);
                    changed = true;
                }
            }
        }
        changed
    }
}

/// Push request body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncPush {
    /// Entries to publish.
    pub entries: Vec<SkillSyncEntry>,
}

/// One entry's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncAck {
    /// Registry id.
    pub skill_id: String,
    /// Version the server now stores, or the rejected incoming version.
    pub version: String,
    /// Server ETag after the operation.
    pub etag: Option<String>,
    /// Whether the server applied the entry.
    pub accepted: bool,
    /// Why it was rejected.
    pub reason: Option<String>,
}

/// Push response body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncPushResponse {
    /// Applied entries.
    pub accepted: Vec<SkillSyncAck>,
    /// Rejected entries.
    pub rejected: Vec<SkillSyncAck>,
    /// Conflicts visible to this user.
    pub conflicts: Vec<SkillSyncConflict>,
    /// User-level cursor after the push.
    pub etag: Option<String>,
    /// Server time, so clients can spot a badly skewed clock.
    pub server_time: DateTime<Utc>,
    /// Whether this relay stores on/off choices (ADR-135). A relay from
    /// before them leaves it out and drops every entry's `enabled`, so a
    /// daemon keeps its choices waiting to be sent until a relay that says
    /// so has them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub enablement: bool,
}

/// Pull request body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncPull {
    /// Cursor from a previous response; `None` asks for everything.
    pub since: Option<String>,
}

/// A conflict as the sync server sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncConflict {
    /// Registry id.
    pub skill_id: String,
    /// Version the server kept.
    pub local_version: Option<String>,
    /// Version that lost.
    pub remote_version: String,
    /// Why the conflict exists.
    pub reason: String,
    /// When the server detected it.
    pub at: DateTime<Utc>,
}

/// Pull response body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SkillSyncPullResponse {
    /// Changed entries since the cursor.
    pub entries: Vec<SkillSyncEntry>,
    /// Conflicts visible to this user.
    pub conflicts: Vec<SkillSyncConflict>,
    /// Cursor for the next pull.
    pub etag: Option<String>,
    /// Server time.
    pub server_time: DateTime<Utc>,
    /// Whether this relay stores on/off choices (ADR-135). A relay from
    /// before them leaves it out and drops every entry's `enabled`, so a
    /// daemon keeps its choices waiting to be sent until a relay that says
    /// so has them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub enablement: bool,
    /// The account's sync switch this answer was served under (ADR-135):
    /// read together with the entries, holding the switch still until they
    /// are read, so it is exactly the switch these entries belong to. A
    /// daemon applies the answer only when it is on at the revision the
    /// daemon read for this sync. A relay from before the switch leaves it
    /// out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub library_sync: Option<crate::connect::LibrarySyncResponse>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_vectors_detect_dominance_and_concurrency() {
        let mut a = SkillVersionVector::default();
        a.clocks.insert("m1".into(), 2);
        let mut b = SkillVersionVector::default();
        b.clocks.insert("m1".into(), 1);
        assert!(a.dominates(&b));
        assert!(!b.dominates(&a));
        assert!(!a.concurrent(&b));

        let mut c = SkillVersionVector::default();
        c.clocks.insert("m1".into(), 1);
        c.clocks.insert("m2".into(), 1);
        assert!(a.concurrent(&c));
    }

    #[test]
    fn sources_serialise_with_a_stable_tag() {
        let source = SkillSource::Git {
            url: "https://example.test/s.git".into(),
            commit: "abc".into(),
            subdir: Some("skills/x".into()),
        };
        let value = serde_json::to_value(&source).unwrap();
        assert_eq!(value["type"], "git");
    }
}
