//! Pre-turn content snapshots for "diff vs agent changes".
//!
//! `git diff` answers "what changed since HEAD". It cannot answer "what did
//! *this turn* change", because a turn starts from a dirty tree and may be one
//! of several turns in the same thread. The daemon therefore records the bytes
//! of each file a turn reports touching, the first time it hears about it, and
//! keys the record by `(thread, turn, path)`.
//!
//! Storage is content-addressed: blobs live once under
//! `<data>/blobs/<aa>/<blake3>`, and each turn has a small JSON manifest under
//! `<data>/snapshots/<thread>/<turn>/manifest.json`. Snapshots are append-only
//! within a turn. Only the complete pre-dispatch tree can authorize Revert.
//! Without it the first observation is available for display only.
//!
//! Snapshots are kept for each thread's last [`KEEP_TURNS_PER_THREAD`] turns
//! and for [`MAX_SNAPSHOT_AGE`] (ADR-123): [`SnapshotStore::prune`] removes
//! older manifests, then the blobs no remaining manifest names.
//!
//! A manifest is only ever replaced whole (a temporary file renamed over it),
//! under a per-manifest lock, so a crash never leaves half a manifest and two
//! captures for one turn never drop each other's entries (ADR-223). A recorded
//! checkpoint tree is kept alive in its repository by a ref,
//! `refs/rein/checkpoints/<install>/<thread>/<turn>`, which the prune deletes
//! with the turn, so `git gc` cannot remove a tree rein still offers to
//! restore. `<install>` is this data directory's own id: two daemons sharing a
//! repository (Windows and WSL on one checkout) each sweep only their own.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use rein_protocol::{DiffBaseline, FsTurnChanges, FsTurnFile, ThreadId, TurnId};
use serde::{Deserialize, Serialize};

use super::line_count::count_lines;
use super::paths::{FsError, ResolveMode, normalize_relative, relative_of, resolve_inside};
use super::{checkpoint, text};

/// One captured file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    /// Workspace-relative path.
    pub path: String,
    /// Whether the file existed at capture time.
    pub existed: bool,
    /// Content address of the captured bytes, when they exist and fit the cap.
    pub blob: Option<String>,
    /// Etag of the captured bytes (`None` for a new file).
    pub etag: Option<String>,
    /// Size at capture time.
    pub size_bytes: u64,
    /// True when the file was too large or could not be safely resolved.
    pub skipped: bool,
    /// The file's Unix permission bits at capture time, when the platform has
    /// them. A restore keeps the current bits and only toggles the exec bit, so
    /// this is what an ignored path was executable as before the turn.
    #[serde(default)]
    pub mode: Option<u32>,
    /// Whether the captured content predates the turn.
    ///
    /// A capture is taken the first time a tool names a path. A shell command
    /// can write the path before that, so a capture can hold mid-turn bytes; it
    /// is the pre-turn state only when the file's own content timestamp is
    /// older than the moment the turn was dispatched (the manifest's
    /// `turn_opened` stamp, less a margin for coarse timestamps).
    #[serde(default)]
    pub pre_turn: bool,
    /// Only true for an unambiguous lookup in the complete checkpoint.
    /// Older first-observation captures are useful for display only.
    #[serde(default)]
    pub authoritative: bool,
}

impl SnapshotEntry {
    /// Whether a Revert may write these bytes back: the checkpoint's copy, or
    /// a first observation of a file nobody had touched since the turn opened
    /// (`pre_turn`, after [`SnapshotStore::review_entries`] checked the
    /// binding). Writing is etag-guarded and puts back exactly the text the
    /// diff shows, so this never authorizes a delete.
    pub(super) fn restorable(&self) -> bool {
        self.existed
            && !self.skipped
            && self.blob.is_some()
            && self.blob == self.etag
            && (self.authoritative || self.pre_turn)
    }

    /// Whether the checkpoint proves the file did not exist before the turn,
    /// the only fact that lets a Revert delete it.
    pub(super) fn proves_absence(&self) -> bool {
        self.authoritative && !self.existed && self.blob.is_none() && self.etag.is_none()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    thread_id: String,
    turn_id: String,
    workspace: String,
    captured_at: DateTime<Utc>,
    /// The git tree whose contents are the complete pre-turn worktree state,
    /// when one was captured. A rewind needs this to cover files no tool call
    /// named.
    #[serde(default)]
    checkpoint: Option<String>,
    /// Whether `checkpoint` covers the whole worktree, untracked files
    /// included.
    ///
    /// A manifest written before this field existed recorded a tracked-only
    /// tree, which is not a complete checkpoint: a rewind must refuse it rather
    /// than restore a partial set. Missing therefore means incomplete.
    #[serde(default)]
    checkpoint_complete: bool,
    /// Recorded only by daemons that bind the checkpoint to a canonical root.
    #[serde(default)]
    checkpoint_prefix: Option<String>,
    /// Repository-relative paths git ignored when the checkpoint was taken.
    ///
    /// The checkpoint tree cannot see them, so their absence from the tree does
    /// not mean they were absent. An older manifest has no list: its checkpoint
    /// predates the completeness of this record and is refused by the restore.
    #[serde(default)]
    ignored: Option<Vec<String>>,
    /// Why this turn's checkpoint cannot be complete, when the capture could
    /// not be taken (too many ignored paths, or a git-version refusal an older
    /// daemon recorded). The restore names this instead of a generic refusal.
    #[serde(default)]
    checkpoint_reason: Option<String>,
    /// Set when the manifest was opened as the turn was dispatched, before
    /// the agent could change anything, so `captured_at` is the turn's start.
    /// A manifest the first tool observation created has a later
    /// `captured_at`, and its timestamps prove nothing about the turn.
    #[serde(default)]
    turn_opened: bool,
    /// The ref that keeps `checkpoint` alive in its repository, and that
    /// repository's common git directory, so the prune can delete the ref
    /// with the turn even after the worktree itself is gone.
    #[serde(default)]
    checkpoint_ref: Option<String>,
    #[serde(default)]
    checkpoint_git_dir: Option<String>,
    files: BTreeMap<String, SnapshotEntry>,
}

impl Manifest {
    fn fresh(workspace: String, thread_id: &ThreadId, turn_id: &TurnId) -> Self {
        Self {
            thread_id: thread_id.to_string(),
            turn_id: turn_id.to_string(),
            workspace,
            captured_at: Utc::now(),
            checkpoint: None,
            checkpoint_complete: false,
            checkpoint_prefix: None,
            ignored: None,
            checkpoint_reason: None,
            turn_opened: false,
            checkpoint_ref: None,
            checkpoint_git_dir: None,
            files: BTreeMap::new(),
        }
    }
}

/// How much older than the turn's start a file's mtime must be before a first
/// observation counts as pre-turn: coarse filesystem timestamps (FAT keeps
/// two seconds) round an edit made just after the start down to before it.
const PRE_TURN_MARGIN: chrono::TimeDelta = chrono::TimeDelta::seconds(2);

/// The content-addressed snapshot store.
#[derive(Clone, Debug)]
pub struct SnapshotStore {
    root: PathBuf,
    /// Held while a blob is written or reused and while the prune decides
    /// to delete one, so a capture that reuses an old blob cannot lose it to a
    /// prune that judged it unreferenced a moment before.
    blob_lock: Arc<Mutex<()>>,
    /// Held while one manifest is read, changed and written back, so two
    /// writers for one turn never drop each other's changes. Striped by the
    /// manifest's path: turns rarely share a stripe.
    manifest_locks: Arc<Vec<Mutex<()>>>,
    slow: Arc<Mutex<SlowCheckouts>>,
    /// This data directory's id, the namespace of its checkpoint refs (see
    /// [`install_id`]).
    install: Arc<str>,
}

/// A missing checkpoint never substitutes for a new one. This cache only
/// decides when another foreground attempt is worth delaying the prompt.
#[derive(Debug, Default)]
struct SlowCheckouts(HashMap<PathBuf, SlowCheckout>);

#[derive(Debug)]
struct SlowCheckout {
    repeated: bool,
    at: std::time::Instant,
    warming: Arc<()>,
}

impl SlowCheckouts {
    fn skip(&mut self, path: &Path, now: std::time::Instant) -> bool {
        let Some(entry) = self.0.get_mut(path) else {
            return false;
        };
        if now.saturating_duration_since(entry.at) < std::time::Duration::from_secs(120) {
            return entry.repeated;
        }
        if entry.repeated {
            // One foreground probe. Other threads sharing this checkout
            // still skip while it runs. A stale warm-up cannot clear it.
            entry.at = now;
            entry.warming = Arc::new(());
        } else {
            self.0.remove(path);
        }
        false
    }

    fn timed_out(&mut self, path: &Path, now: std::time::Instant) -> Arc<()> {
        if let Some(entry) = self.0.get_mut(path) {
            entry.at = now;
            entry.repeated = true;
            return entry.warming.clone();
        }
        if self.0.len() >= 128
            && let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
        {
            self.0.remove(&oldest);
        }
        let warming = Arc::new(());
        self.0.insert(
            path.to_owned(),
            SlowCheckout {
                repeated: false,
                at: now,
                warming: warming.clone(),
            },
        );
        warming
    }

    fn warmed(&mut self, path: &Path, epoch: &Arc<()>) {
        if self
            .0
            .get(path)
            .is_some_and(|entry| Arc::ptr_eq(epoch, &entry.warming))
        {
            self.0.remove(path);
        }
    }
}

/// The file in the data directory that holds [`SnapshotStore::install`].
const INSTALL_ID_FILE: &str = "snapshot-install-id";

/// How many stripes [`SnapshotStore::manifest_locks`] has.
const MANIFEST_LOCKS: usize = 64;

/// How long past the capture budget the dispatch waits for a checkpoint that
/// is just being finished.
const CHECKPOINT_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Largest file captured into a snapshot.
const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;

/// How many of a thread's most recent turns keep their snapshots. Older turns
/// can still be rewound, but no longer with their files (ADR-123).
pub const KEEP_TURNS_PER_THREAD: usize = 100;

/// How long a turn's snapshot is kept at most.
pub const MAX_SNAPSHOT_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);

/// How old an unreferenced blob must be before the prune removes it. A
/// capture writes its blob before its manifest; this keeps a blob a capture
/// has just written (or reused) out of reach until its manifest exists.
const BLOB_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// What one prune removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Turn manifests removed.
    pub turns: usize,
    /// Blob files removed.
    pub blobs: usize,
    /// Checkpoint refs removed from repositories.
    pub refs: usize,
}

/// What the prune keeps and for how long.
#[derive(Clone, Copy, Debug)]
pub struct Retention {
    /// Turns kept per thread, newest first.
    pub turns_per_thread: usize,
    /// The oldest a kept turn may be.
    pub max_age: std::time::Duration,
    /// How old an unreferenced blob must be before it is removed.
    pub blob_grace: std::time::Duration,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            turns_per_thread: KEEP_TURNS_PER_THREAD,
            max_age: MAX_SNAPSHOT_AGE,
            blob_grace: BLOB_GRACE,
        }
    }
}

impl SnapshotStore {
    /// Opens (and creates) the store under the daemon data directory.
    pub fn new(data_dir: &Path) -> Result<Self, FsError> {
        let root = data_dir.join("snapshots");
        fs::create_dir_all(&root).map_err(|error| FsError::Io(error.to_string()))?;
        fs::create_dir_all(data_dir.join("blobs"))
            .map_err(|error| FsError::Io(error.to_string()))?;
        let install = install_id(data_dir)?;
        Ok(Self {
            root,
            blob_lock: Arc::new(Mutex::new(())),
            manifest_locks: Arc::new((0..MANIFEST_LOCKS).map(|_| Mutex::new(())).collect()),
            install: install.into(),
            slow: Default::default(),
        })
    }

    /// Removes the snapshots past the retention: every turn but each thread's
    /// newest [`Retention::turns_per_thread`], every turn older than
    /// [`Retention::max_age`], then the blobs no remaining manifest names
    /// (ADR-123).
    ///
    /// Nothing is removed while a restore journal exists: a rewind in flight,
    /// or one a crash interrupted, may still need any of it. Only snapshot
    /// blobs are considered; attachments share the `blobs` folder under a
    /// different file name and are never touched.
    pub fn prune(&self, now: SystemTime, retention: Retention) -> PruneReport {
        self.prune_except(now, retention, &HashSet::new())
    }

    fn prune_except(
        &self,
        now: SystemTime,
        retention: Retention,
        protected: &HashSet<String>,
    ) -> PruneReport {
        let mut report = PruneReport::default();
        let mut referenced = HashSet::new();
        let mut complete = true;
        let dir = self.restores_dir();
        let journals = fs::read_dir(&dir)
            .map(|mut entries| {
                entries.any(|entry| {
                    let Ok(entry) = entry else { return true };
                    let path = entry.path();
                    let name = entry.file_name();
                    if let Some(name) = name.to_str()
                        && name.ends_with(".tmp")
                    {
                        prune_abandoned_stage(&entry, name, now, None);
                    }
                    if name.as_encoded_bytes().ends_with(b".json.aside") {
                        // A retired journal can own the last copy of someone's
                        // edits. An unreadable one may name any blob.
                        complete &= entry.file_type().is_ok_and(|kind| kind.is_file())
                            && crate::rewind::keep_retired_blobs(&path, &mut referenced);
                    }
                    path.extension().is_some_and(|ext| ext == "json")
                })
            })
            .unwrap_or_else(|error| {
                // A dangling link can point at an unavailable inventory.
                // Only a missing directory means there is nothing to keep.
                error.kind() != std::io::ErrorKind::NotFound
                    || !dir
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            });
        if journals {
            return report;
        }
        let Ok(threads) = fs::read_dir(&self.root) else {
            return report;
        };
        let cutoff: DateTime<Utc> = DateTime::<Utc>::from(now)
            - chrono::Duration::from_std(retention.max_age).unwrap_or_default();
        // Every repository a manifest kept a checkpoint ref in, kept or not.
        let mut git_dirs: HashSet<PathBuf> = HashSet::new();
        // Per repository, the (ref, tree) each removed turn's manifest
        // recorded, whatever install folder the ref sits in.
        let mut released: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
        for thread in threads {
            let Ok(thread) = thread else {
                complete = false;
                continue;
            };
            let thread_dir = thread.path();
            let held = protected.contains(thread.file_name().to_string_lossy().as_ref());
            match thread.file_type() {
                Ok(kind) if !kind.is_dir() => continue,
                Err(_) => {
                    complete = false;
                    continue;
                }
                Ok(_) => {}
            }
            let Ok(turns) = fs::read_dir(&thread_dir) else {
                complete = false;
                continue;
            };
            let mut kept = Vec::new();
            for turn in turns {
                let Ok(turn) = turn else {
                    complete = false;
                    continue;
                };
                match turn.file_type() {
                    Ok(kind) if !kind.is_dir() => continue,
                    Err(_) => {
                        complete = false;
                        continue;
                    }
                    Ok(_) => {}
                }
                let folder = turn.path();
                let manifest_path = folder.join("manifest.json");
                let Some(manifest) = self.load_manifest(&manifest_path) else {
                    // A crash before the first manifest can leave an empty
                    // file or just its folder. Recheck under the writer lock.
                    let _lock = self.manifest_lock(&manifest_path);
                    let expired = |meta: fs::Metadata| {
                        meta.modified()
                            .is_ok_and(|time| DateTime::<Utc>::from(time) < cutoff)
                    };
                    let abandoned = match manifest_path.symlink_metadata() {
                        Ok(meta) => meta.is_file() && meta.len() == 0 && expired(meta),
                        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                    };
                    if !held
                        && abandoned
                        && folder
                            .symlink_metadata()
                            .is_ok_and(|meta| meta.is_dir() && expired(meta))
                        && fs::remove_dir_all(&folder).is_ok()
                    {
                        report.turns += 1;
                    } else {
                        tracing::warn!(path=%manifest_path.display(),held,"missing or unreadable snapshot manifest defers blob and checkpoint cleanup");
                        complete = false;
                    }
                    continue;
                };
                let name = turn.file_name().to_string_lossy().into_owned();
                kept.push((manifest.captured_at, name, turn.path(), Some(manifest)));
            }
            // Newest first; turn ids are time-ordered, so they break a tie.
            kept.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
            // A turn's marker with nothing captured yet (every turn opens one
            // at dispatch) holds no blobs and takes no slot: a long chat must
            // not push out the last turns that changed files.
            let mut slots = 0;
            for (captured, _, path, manifest) in kept {
                if let Some(git_dir) = manifest
                    .as_ref()
                    .and_then(|manifest| manifest.checkpoint_git_dir.as_deref())
                {
                    git_dirs.insert(PathBuf::from(git_dir));
                }
                let empty = manifest.as_ref().is_some_and(|manifest| {
                    manifest.files.is_empty() && manifest.checkpoint.is_none()
                });
                let index = slots;
                if !empty {
                    slots += 1;
                }
                if held || (index < retention.turns_per_thread && captured >= cutoff) {
                    if let Some(manifest) = manifest {
                        referenced
                            .extend(manifest.files.into_values().filter_map(|entry| entry.blob));
                    }
                    continue;
                }
                // Under the turn's manifest lock, so a capture's
                // read-change-write never straddles the removal: one that
                // lands afterwards starts a fresh manifest of its own.
                let removed = {
                    let _lock = self.manifest_lock(&path.join("manifest.json"));
                    fs::remove_dir_all(&path)
                };
                match removed {
                    Ok(()) => {
                        report.turns += 1;
                        if let Some(Manifest {
                            checkpoint: Some(tree),
                            checkpoint_ref: Some(name),
                            checkpoint_git_dir: Some(git_dir),
                            ..
                        }) = manifest
                        {
                            released
                                .entry(PathBuf::from(git_dir))
                                .or_default()
                                .push((name, tree));
                        }
                    }
                    Err(error) => {
                        tracing::debug!(%error, path = %path.display(), "a turn snapshot could not be removed");
                        // Still on disk, so its blobs are still needed.
                        if let Some(manifest) = manifest {
                            referenced.extend(
                                manifest.files.into_values().filter_map(|entry| entry.blob),
                            );
                        }
                    }
                }
            }
            // An empty thread folder is gone too (fails harmlessly otherwise).
            let _ = fs::remove_dir(&thread_dir);
        }
        // A missing manifest could still name any blob or checkpoint ref.
        // Only remove precisely identified expired turns on a partial scan.
        if complete {
            report.blobs = self.prune_blobs(&referenced, now, retention.blob_grace);
        }
        for git_dir in git_dirs {
            if let Some(refs) = released.get(&git_dir) {
                report.refs += self.release_refs(&git_dir, refs);
            }
            if complete {
                report.refs += self.prune_refs(&git_dir, protected);
            }
        }
        report
    }

    /// Deletes the refs removed turns' manifests recorded, each only while it
    /// still names the tree its manifest recorded.
    ///
    /// The manifest names its own ref, so this needs no install id: a ref
    /// written under an id the data directory has since lost (or replaced as
    /// damaged) is deleted with its turn all the same, which the sweep of this
    /// install's folder alone would never do.
    fn release_refs(&self, git_dir: &Path, released: &[(String, String)]) -> usize {
        if !git_dir.is_dir() {
            return 0;
        }
        let refs = match crate::worktrees::git::checkpoint_refs(git_dir, CHECKPOINT_REFS) {
            Ok(refs) => refs,
            Err(error) => {
                tracing::debug!(%error, "could not list a repository's checkpoint refs");
                return 0;
            }
        };
        let wanted: HashSet<&(String, String)> = released.iter().collect();
        // Listed first, so one ref that moved on, or is already gone, never
        // fails the transaction for the rest. A turn recreated since its
        // removal keeps a ref it stands behind again.
        let doomed: Vec<(String, String)> = refs
            .into_iter()
            .filter(|pair| wanted.contains(pair) && !self.stands_behind(&pair.0, &pair.1))
            .collect();
        if doomed.is_empty() {
            return 0;
        }
        match crate::worktrees::git::drop_checkpoint_refs(git_dir, &doomed) {
            Ok(()) => doomed.len(),
            Err(error) => {
                tracing::debug!(%error, "could not delete a removed turn's checkpoint ref");
                0
            }
        }
    }

    /// Deletes this install's checkpoint refs in one repository that no
    /// manifest still stands behind: its turn was pruned, or its checkpoint
    /// was replaced. Refs outside this install's namespace (another daemon's
    /// sharing the repository) are never listed here; outside it, only a
    /// removed turn's own recorded ref is deleted (see `release_refs`).
    ///
    /// A manifest is written before its ref, so a capture in progress is never
    /// mistaken for a stray one.
    fn prune_refs(&self, git_dir: &Path, protected: &HashSet<String>) -> usize {
        if !git_dir.is_dir() {
            return 0;
        }
        let refs = match crate::worktrees::git::checkpoint_refs(git_dir, &self.refs_prefix()) {
            Ok(refs) => refs,
            Err(error) => {
                tracing::debug!(%error, "could not list a repository's checkpoint refs");
                return 0;
            }
        };
        let stray: Vec<(String, String)> = refs
            .into_iter()
            .filter(|(name, _)| {
                !name
                    .strip_prefix(&self.refs_prefix())
                    .and_then(|rest| rest.split_once('/'))
                    .is_some_and(|(thread, _)| protected.contains(thread))
            })
            .filter(|(name, object)| !self.stands_behind(name, object))
            .collect();
        if stray.is_empty() {
            return 0;
        }
        match crate::worktrees::git::drop_checkpoint_refs(git_dir, &stray) {
            Ok(()) => stray.len(),
            Err(error) => {
                tracing::debug!(%error, "could not delete stray checkpoint refs");
                0
            }
        }
    }

    /// Whether a kept manifest records `object` under the ref `name`.
    fn stands_behind(&self, name: &str, object: &str) -> bool {
        let Some((thread, turn)) = name
            .strip_prefix(&self.refs_prefix())
            .and_then(|rest| rest.split_once('/'))
        else {
            return false;
        };
        if turn.contains('/')
            || safe_component(thread).ok().as_deref() != Some(thread)
            || safe_component(turn).ok().as_deref() != Some(turn)
        {
            return false;
        }
        self.load_manifest(&self.root.join(thread).join(turn).join("manifest.json"))
            .is_some_and(|manifest| {
                manifest.checkpoint.as_deref() == Some(object)
                    && manifest.checkpoint_ref.as_deref() == Some(name)
            })
    }

    /// Removes snapshot blobs that no kept manifest names and that are older
    /// than `grace`.
    fn prune_blobs(
        &self,
        referenced: &HashSet<String>,
        now: SystemTime,
        grace: std::time::Duration,
    ) -> usize {
        let blobs = self.root.parent().unwrap_or(&self.root).join("blobs");
        let Ok(shards) = fs::read_dir(&blobs) else {
            return 0;
        };
        let mut removed = 0;
        for shard in shards.flatten() {
            let shard_name = shard.file_name().to_string_lossy().into_owned();
            if shard_name.len() != 2 || !shard.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(files) = fs::read_dir(shard.path()) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                if name.ends_with(".tmp") {
                    prune_abandoned_stage(&file, &name, now, Some(&shard_name));
                    continue;
                }
                // A snapshot blob is named by its whole address under the
                // shard of its first two characters; an attachment is named
                // by the rest of its id, so it never matches.
                let snapshot_blob = name.len() == 64
                    && name.starts_with(&shard_name)
                    && name.bytes().all(|byte| byte.is_ascii_hexdigit());
                if !snapshot_blob || referenced.contains(&name) {
                    continue;
                }
                let _guard = self
                    .blob_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let old = file
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|modified| {
                        now.duration_since(modified).is_ok_and(|age| age >= grace)
                    });
                if old && fs::remove_file(file.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Records the current bytes of `paths` for one turn.
    ///
    /// Paths already captured for the turn are left alone: the first
    /// observation selects the path, the checkpoint supplies its base. Returns
    /// the number of new entries.
    ///
    /// Files are read, and the checkpoint asked, without the manifest lock:
    /// only the final reload, merge and write hold it, so a capture naming many
    /// files never makes another writer for the turn wait on file reads or git
    /// (ADR-223). An entry another capture recorded meanwhile wins.
    pub fn capture(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        paths: &[String],
    ) -> Result<usize, FsError> {
        let canonical = workspace
            .canonicalize()
            .map_err(|error| FsError::Io(error.to_string()))?;
        let workspace = canonical.as_path();
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        // A damaged manifest is reported once, by the write below.
        let seen = self.load_manifest(&manifest_path).unwrap_or_else(|| {
            Manifest::fresh(workspace.display().to_string(), thread_id, turn_id)
        });
        let basis = CaptureBasis::of(&seen, workspace);
        let mut observed: Vec<(String, SnapshotEntry, Option<SnapshotEntry>)> = Vec::new();
        for raw in paths {
            let Ok(relative) = normalize_relative(raw) else {
                continue;
            };
            if relative.as_os_str().is_empty() {
                continue;
            }
            let rel = relative_of(workspace, &workspace.join(&relative));
            if seen.files.contains_key(&rel) || observed.iter().any(|(path, ..)| *path == rel) {
                continue;
            }
            let entry = self.capture_one(workspace, &rel, basis.turn_started)?;
            let based = match (&basis.checkpoint, entry.skipped) {
                (Some((tree, prefix, ignored)), false) => {
                    match checkpoint::lookup(
                        workspace,
                        tree,
                        prefix,
                        ignored,
                        &rel,
                        MAX_SNAPSHOT_BYTES,
                    ) {
                        Some(base) => {
                            let mut based = entry.clone();
                            based.authoritative = true;
                            based.pre_turn = true;
                            based.existed = base.is_some();
                            based.size_bytes = base.as_ref().map_or(0, |bytes| bytes.len() as u64);
                            based.blob = base
                                .as_deref()
                                .map(|bytes| self.store_blob(bytes))
                                .transpose()?;
                            based.etag.clone_from(&based.blob);
                            Some(based)
                        }
                        None => None,
                    }
                }
                _ => None,
            };
            observed.push((rel, entry, based));
        }
        if observed.is_empty() {
            return Ok(0);
        }
        #[cfg(test)]
        if let Some(seam) = CAPTURE_SEAM.with(|seam| seam.borrow_mut().take()) {
            seam();
        }
        let _lock = self.manifest_lock(&manifest_path);
        let mut manifest = self.load_or_fresh(&manifest_path, workspace, thread_id, turn_id);
        // The checkpoint or the turn's start may have changed since the files
        // were read. An entry read against another basis keeps only what holds
        // without it: no checkpoint base, and no pre-turn claim.
        let current = CaptureBasis::of(&manifest, workspace);
        let mut added = 0;
        for (rel, mut entry, based) in observed {
            if manifest.files.contains_key(&rel) {
                continue;
            }
            let entry = match based {
                Some(based) if current.checkpoint == basis.checkpoint => based,
                _ => {
                    if current.turn_started != basis.turn_started {
                        entry.pre_turn = false;
                    }
                    entry
                }
            };
            manifest.files.insert(rel, entry);
            added += 1;
        }
        if added > 0 {
            self.save_manifest(&manifest_path, &manifest)?;
        }
        Ok(added)
    }

    fn capture_one(
        &self,
        workspace: &Path,
        rel: &str,
        turn_started: Option<DateTime<Utc>>,
    ) -> Result<SnapshotEntry, FsError> {
        let unavailable = |missing: bool| SnapshotEntry {
            path: rel.to_owned(),
            existed: !missing,
            blob: None,
            etag: None,
            size_bytes: 0,
            skipped: !missing,
            mode: None,
            pre_turn: false,
            authoritative: false,
        };
        let Ok(None) = super::first_symlink(workspace, rel) else {
            return Ok(unavailable(false));
        };
        let path = workspace.join(normalize_relative(rel)?);
        let metadata = match fs::symlink_metadata(&path) {
            Err(error) => return Ok(unavailable(error.kind() == std::io::ErrorKind::NotFound)),
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => return Ok(unavailable(false)),
        };
        let Ok(path) = resolve_inside(workspace, rel, ResolveMode::Existing) else {
            return Ok(unavailable(false));
        };
        if checkpoint::identity(&relative_of(workspace, &path)) != checkpoint::identity(rel) {
            return Ok(unavailable(false));
        }
        let pre_turn = metadata
            .modified()
            .map(DateTime::<Utc>::from)
            .is_ok_and(|modified| {
                turn_started.is_some_and(|started| modified + PRE_TURN_MARGIN <= started)
            });
        let mode = mode_of(&metadata);
        if metadata.len() > MAX_SNAPSHOT_BYTES {
            return Ok(SnapshotEntry {
                path: rel.to_owned(),
                existed: true,
                blob: None,
                etag: None,
                size_bytes: metadata.len(),
                skipped: true,
                mode,
                pre_turn,
                authoritative: false,
            });
        }
        let Ok(bytes) = fs::read(&path) else {
            return Ok(unavailable(false));
        };
        let etag = text::etag(&bytes);
        self.write_blob(&etag, &bytes)?;
        Ok(SnapshotEntry {
            path: rel.to_owned(),
            existed: true,
            blob: Some(etag.clone()),
            etag: Some(etag),
            size_bytes: metadata.len(),
            skipped: false,
            mode,
            pre_turn,
            authoritative: false,
        })
    }

    /// Entries captured for one turn, path-sorted.
    pub fn entries(&self, thread_id: &ThreadId, turn_id: &TurnId) -> Vec<SnapshotEntry> {
        let Ok(path) = self.manifest_path(thread_id, turn_id) else {
            return Vec::new();
        };
        self.load_manifest(&path)
            .map(|manifest| manifest.files.into_values().collect())
            .unwrap_or_default()
    }

    /// One entry for a path, when it was captured.
    pub fn entry(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        rel: &str,
    ) -> Option<SnapshotEntry> {
        self.entries(thread_id, turn_id)
            .into_iter()
            .find(|entry| entry.path == rel)
    }

    // Check the binding again when presenting a list, diff or applying a
    // mutation. A workspace alias may now lead to a different checkout.
    pub(super) fn review_entries(
        &self,
        root: &Path,
        thread: &ThreadId,
        turn: &TurnId,
    ) -> Vec<SnapshotEntry> {
        let Some(manifest) = self
            .manifest_path(thread, turn)
            .ok()
            .and_then(|path| self.load_manifest(&path))
        else {
            return Vec::new();
        };
        let bound = Path::new(&manifest.workspace) == root
            && manifest.thread_id == thread.as_str()
            && manifest.turn_id == turn.as_str();
        let trusted = bound
            && manifest.checkpoint_complete
            && manifest.ignored.is_some()
            && manifest.checkpoint.is_some()
            && manifest.checkpoint_prefix.is_some();
        // A first observation's `pre_turn` means something only when the
        // manifest was opened at dispatch (an older manifest's is ignored).
        let observed = bound && manifest.turn_opened;
        let mut seen = HashSet::new();
        let mut aliases = HashSet::new();
        for path in manifest.files.keys() {
            let key = checkpoint::identity(path);
            if !seen.insert(key.clone()) {
                aliases.insert(key);
            }
        }
        manifest
            .files
            .into_iter()
            .map(|(key, mut entry)| {
                let unique = key == entry.path && !aliases.contains(&checkpoint::identity(&key));
                entry.authoritative &= trusted && unique;
                entry.pre_turn &= entry.authoritative || (observed && unique);
                entry
            })
            .collect()
    }

    /// The files one turn changed, compared with the current working tree.
    pub fn turn_changes(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> FsTurnChanges {
        let canonical = workspace.canonicalize().ok();
        let workspace = canonical.as_deref().unwrap_or(workspace);
        let entries = canonical
            .as_deref()
            .map(|root| self.review_entries(root, thread_id, turn_id))
            .unwrap_or_default();
        let complete = self.checkpoint(thread_id, turn_id).is_some();
        let mut files = Vec::new();
        for entry in &entries {
            // Reading the current bytes must not follow a symlink out of the
            // workspace. A path that now escapes is skipped, never reported.
            let current = match resolve_inside(workspace, &entry.path, ResolveMode::Existing) {
                Ok(path) => match fs::read(path) {
                    Ok(bytes) => Some(bytes),
                    Err(_) => continue,
                },
                Err(FsError::NotFound(_))
                    if matches!(
                        workspace.join(&entry.path).symlink_metadata(),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound
                    ) =>
                {
                    None
                }
                Err(_) => continue,
            };
            let before = entry.blob.as_deref().and_then(|blob| self.read_blob(blob));
            let before_text = before.as_deref().and_then(text::decode);
            let after_text = current.as_deref().and_then(text::decode);
            // Counted by the review pane's rule, so the change set and the
            // diff it opens never disagree.
            let (added, removed) = count_lines(
                before_text.as_ref().map(|decoded| decoded.text.as_str()),
                after_text.as_ref().map(|decoded| decoded.text.as_str()),
            );
            if added == 0 && removed == 0 && entry.etag == current.as_deref().map(text::etag) {
                continue;
            }
            files.push(FsTurnFile {
                path: entry.path.clone(),
                added,
                removed,
                before_etag: entry.etag.clone(),
                after_etag: current.as_deref().map(text::etag),
                // Only the checkpoint proves the turn created a file. Bytes
                // a Revert may write back (the checkpoint's, or a pre-turn
                // first observation) are `present`; anything else, including
                // a file too large to keep or a blob since lost, is unknown.
                baseline: Some(if entry.proves_absence() {
                    DiffBaseline::Absent
                } else if entry.restorable() && before.is_some() {
                    DiffBaseline::Present
                } else {
                    DiffBaseline::Unavailable
                }),
            });
        }
        files.sort_by(|left, right| left.path.cmp(&right.path));
        FsTurnChanges {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            note: entries.is_empty().then(|| {
                "No snapshots recorded for this turn yet. They are captured as the turn reports file tool calls."
                    .into()
            }),
            files,
            complete,
        }
    }

    /// Reads a captured blob by content address.
    pub fn read_blob(&self, address: &str) -> Option<Vec<u8>> {
        if address.len() != 64 || !address.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        fs::read(self.blob_path(address)).ok()
    }

    /// Stores bytes and returns their content address.
    ///
    /// The restore journal keeps the bytes a rewind replaced here, so a crash
    /// between applying files and committing the cut can put them back.
    pub fn store_blob(&self, bytes: &[u8]) -> Result<String, FsError> {
        let address = text::etag(bytes);
        self.write_blob(&address, bytes)?;
        Ok(address)
    }

    /// Opens a turn's manifest as the turn is dispatched, before the agent can
    /// change anything, so its `captured_at` is the turn's start.
    ///
    /// A first observation of a file whose mtime predates that moment holds
    /// the pre-turn bytes, which Revert may write back (never delete) without
    /// a checkpoint. An existing manifest is left alone: a recovered retry
    /// keeps its original start.
    ///
    /// The dispatch calls this inline on every turn, so it stays a few small
    /// syscalls: no manifest lock, no flush. The marker is staged beside the
    /// manifest and moved into place only if no manifest exists, so it never
    /// replaces another writer's record. Unflushed, a crash can leave the
    /// marker lost or damaged (an empty file the link kept), and both are
    /// fail-safe: a lost one makes the turn's first observations claim nothing
    /// about its start, and a damaged one is replaced by the next writer and
    /// named by a restore, never read as a start.
    pub fn open_turn(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Result<(), FsError> {
        let io = |error: std::io::Error| FsError::Io(error.to_string());
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        if manifest_path.exists() {
            return Ok(());
        }
        let root = workspace.canonicalize().map_err(io)?;
        let mut manifest = Manifest::fresh(root.display().to_string(), thread_id, turn_id);
        manifest.turn_opened = true;
        let json =
            serde_json::to_vec_pretty(&manifest).map_err(|error| FsError::Io(error.to_string()))?;
        let parent = manifest_path.parent().ok_or_else(|| {
            FsError::Io(format!("{} has no parent folder", manifest_path.display()))
        })?;
        fs::create_dir_all(parent).map_err(io)?;
        let mut staged = tempfile::Builder::new()
            .prefix(".manifest-")
            .suffix(".tmp")
            .tempfile_in(parent)
            .map_err(io)?;
        staged.write_all(&json).map_err(io)?;
        match staged.persist_noclobber(&manifest_path) {
            Ok(_) => Ok(()),
            // Another writer got there first: its record stands.
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(io(error.error)),
        }
    }

    /// The turn's start, when its manifest was opened at dispatch.
    #[cfg(test)]
    pub(crate) fn turn_opened_at(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Option<DateTime<Utc>> {
        let manifest = self.load_manifest(&self.manifest_path(thread_id, turn_id).ok()?)?;
        manifest.turn_opened.then_some(manifest.captured_at)
    }

    /// Records the complete pre-turn git tree for a turn.
    ///
    /// `ignored` is the checkpoint's ignored listing (see
    /// [`crate::worktrees::git::Checkpoint::ignored`]); it is stored with the
    /// tree so a restore can tell an ignored path's absence from an absence
    /// that is authoritative. The tree is then kept alive by a ref in its
    /// repository (see [`SnapshotStore::prune`]).
    pub fn record_checkpoint(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        commit: &str,
        ignored: &[String],
    ) -> Result<(), FsError> {
        let root = workspace
            .canonicalize()
            .map_err(|error| FsError::Io(error.to_string()))?;
        let binding = CheckpointBinding::of(&root, None);
        let reference =
            self.write_checkpoint(&root, thread_id, turn_id, commit, ignored, &binding)?;
        keep_checkpoint(&root, reference.as_deref(), commit);
        Ok(())
    }

    /// Writes a checkpoint into the turn's manifest and returns the ref that
    /// should keep it alive. The ref is written afterwards, never before: a
    /// ref no manifest stands behind is swept as stray by the prune.
    fn write_checkpoint(
        &self,
        root: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        commit: &str,
        ignored: &[String],
        binding: &CheckpointBinding,
    ) -> Result<Option<String>, FsError> {
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        let _lock = self.manifest_lock(&manifest_path);
        let mut manifest = self.load_or_fresh(&manifest_path, root, thread_id, turn_id);
        manifest.workspace = root
            .to_str()
            .ok_or_else(|| FsError::Invalid("workspace is not UTF-8".into()))?
            .to_owned();
        manifest.checkpoint_prefix.clone_from(&binding.prefix);
        manifest.checkpoint = Some(commit.to_owned());
        // The capture stages the whole worktree in git, untracked files
        // included, so a recorded checkpoint is complete by construction.
        manifest.checkpoint_complete = true;
        manifest.ignored = Some(ignored.to_vec());
        manifest.checkpoint_reason = None;
        // Without a repository to name there is no ref; an earlier record's
        // repository stays, so the prune still sweeps the ref it left.
        let git_dir = binding
            .git_dir
            .as_deref()
            .and_then(Path::to_str)
            .map(str::to_owned);
        let reference = match git_dir {
            Some(_) => Some(self.checkpoint_ref(thread_id, turn_id)?),
            None => None,
        };
        if git_dir.is_some() {
            manifest.checkpoint_git_dir = git_dir;
        }
        manifest.checkpoint_ref.clone_from(&reference);
        self.save_manifest(&manifest_path, &manifest)?;
        Ok(reference)
    }

    /// Captures the turn's complete pre-turn checkpoint before its prompt is
    /// sent, giving up after [`crate::worktrees::git::CHECKPOINT_BUDGET`]
    /// (ADR-223).
    ///
    /// A capture that runs out of time records why, so the turn's restore
    /// names it, and the prompt goes without a checkpoint. Git keeps working
    /// after that only to remember the checkout's files for the next turn; it
    /// never records a checkpoint taken after the prompt left.
    pub async fn capture_turn_checkpoint(
        &self,
        workspace: PathBuf,
        thread_id: ThreadId,
        turn_id: TurnId,
    ) -> CheckpointOutcome {
        self.capture_turn_checkpoint_with(
            workspace,
            thread_id,
            turn_id,
            crate::worktrees::git::CHECKPOINT_BUDGET,
            crate::worktrees::git::checkpoint_commit_within,
            crate::worktrees::git::warm_checkpoint_cache,
        )
        .await
    }

    /// [`Self::capture_turn_checkpoint`] with its budget, capture and warm-up
    /// given, for tests.
    pub(crate) async fn capture_turn_checkpoint_with<C, W>(
        &self,
        workspace: PathBuf,
        thread_id: ThreadId,
        turn_id: TurnId,
        budget: std::time::Duration,
        capture: C,
        warm: W,
    ) -> CheckpointOutcome
    where
        C: FnOnce(
                &Path,
                std::time::Instant,
            ) -> Result<
                Option<crate::worktrees::git::Checkpoint>,
                crate::worktrees::git::CaptureError,
            > + Send
            + 'static,
        W: FnOnce(&Path) -> bool + Send + 'static,
    {
        use crate::worktrees::git::{CAPTURE_TOO_SLOW, CaptureError};
        let now = std::time::Instant::now();
        if lock(&self.slow).skip(&workspace, now) {
            let store = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                store.record_checkpoint_incomplete(
                    &workspace,
                    &thread_id,
                    &turn_id,
                    CAPTURE_TOO_SLOW,
                )
            })
            .await;
            return CheckpointOutcome::TooSlow;
        }
        let deadline = now + budget;
        let gate = Arc::new(Mutex::new(Gate::Capturing));
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let store = self.clone();
        let worker_gate = Arc::clone(&gate);
        let (thread, turn) = (thread_id.clone(), turn_id.clone());
        let fallback = workspace.clone();
        tokio::task::spawn_blocking(move || {
            // Pin the same root for Git and the recorded checkpoint, even if
            // a project alias is retargeted while Git runs.
            let Ok(root) = workspace.canonicalize() else {
                let _ = sender.send(CheckpointOutcome::Missing);
                return;
            };
            let git_root = crate::worktrees::git::norm(&root);
            // Where the checkpoint sits does not depend on what it holds, so
            // it is asked first, under the same deadline (ADR-223 §1).
            let binding = CheckpointBinding::of(&root, Some(deadline));
            let captured = capture(&git_root, deadline);
            // Files read before this claim predate the prompt: the dispatch
            // sends it only after the claim or after abandoning the capture.
            let late_epoch = {
                let mut gate = lock(&worker_gate);
                match &*gate {
                    Gate::Capturing => {
                        *gate = Gate::Recording;
                        None
                    }
                    Gate::Abandoned(epoch) => Some(epoch.clone()),
                    Gate::Recording => unreachable!("only one checkpoint worker"),
                }
            };
            let claimed = late_epoch.is_none();
            let slow = matches!(captured, Err(CaptureError::TooSlow));
            let mut reference = None;
            let outcome = match captured {
                _ if !claimed => CheckpointOutcome::TooSlow,
                Ok(Some(checkpoint)) => {
                    match store.write_checkpoint(
                        &root,
                        &thread,
                        &turn,
                        &checkpoint.tree,
                        &checkpoint.ignored,
                        &binding,
                    ) {
                        Ok(written) => {
                            reference = Some((written, checkpoint.tree));
                            CheckpointOutcome::Recorded
                        }
                        Err(error) => {
                            tracing::debug!(%error, "could not record the turn's checkpoint");
                            CheckpointOutcome::Missing
                        }
                    }
                }
                // The repository could not be captured at all: there is no
                // complete checkpoint, and the restore says so.
                Ok(None) => CheckpointOutcome::Missing,
                // The capture itself cannot be complete. Keep the reason so the
                // restore names it instead of a generic refusal.
                Err(CaptureError::Incomplete(reason)) => {
                    let _ = store.record_checkpoint_incomplete(&root, &thread, &turn, &reason);
                    CheckpointOutcome::Incomplete(reason)
                }
                Err(CaptureError::TooSlow) => {
                    let _ =
                        store.record_checkpoint_incomplete(&root, &thread, &turn, CAPTURE_TOO_SLOW);
                    CheckpointOutcome::TooSlow
                }
            };
            let warming = if claimed && slow {
                Some(lock(&store.slow).timed_out(&workspace, std::time::Instant::now()))
            } else {
                if claimed {
                    lock(&store.slow).0.remove(&workspace);
                }
                late_epoch
            };
            let _ = sender.send(outcome);
            if let Some((written, tree)) = reference {
                keep_checkpoint(&root, written.as_deref(), &tree);
            }
            if slow
                && warm(&git_root)
                && let Some(epoch) = warming
            {
                lock(&store.slow).warmed(&workspace, &epoch);
            }
        });
        let late = deadline + CHECKPOINT_GRACE;
        if let Ok(Ok(outcome)) = tokio::time::timeout_at(late.into(), receiver).await {
            return outcome;
        }
        let abandoned = {
            let mut gate = lock(&gate);
            let abandoned = matches!(*gate, Gate::Capturing);
            if abandoned {
                // Transfer the exact timeout generation before the worker
                // can warm the checkout. A later probe owns a new generation.
                *gate = Gate::Abandoned(
                    lock(&self.slow).timed_out(&fallback, std::time::Instant::now()),
                );
            }
            abandoned
        };
        if !abandoned {
            // The capture finished in time and is being written down.
            return CheckpointOutcome::Recording;
        }
        let store = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store.record_checkpoint_incomplete(&fallback, &thread_id, &turn_id, CAPTURE_TOO_SLOW)
        })
        .await;
        CheckpointOutcome::TooSlow
    }

    /// Records that one turn's checkpoint could not be taken completely.
    ///
    /// The reason is kept so a restore says why it refuses instead of only
    /// that no complete checkpoint exists.
    pub fn record_checkpoint_incomplete(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        reason: &str,
    ) -> Result<(), FsError> {
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        let _lock = self.manifest_lock(&manifest_path);
        let mut manifest = self.load_or_fresh(&manifest_path, workspace, thread_id, turn_id);
        manifest.checkpoint = None;
        manifest.checkpoint_complete = false;
        manifest.ignored = None;
        // The repository stays recorded so the prune sweeps a ref an earlier
        // record left; no ref is claimed any more.
        manifest.checkpoint_ref = None;
        manifest.checkpoint_reason = Some(reason.to_owned());
        self.save_manifest(&manifest_path, &manifest)
    }

    /// Why a turn's files cannot be restored, naming the recorded reason when
    /// the checkpoint itself could not be taken.
    pub fn checkpoint_refusal(&self, thread_id: &ThreadId, turn_id: &TurnId) -> String {
        let reason = match self
            .manifest_path(thread_id, turn_id)
            .map(|path| self.read_manifest(&path))
        {
            Ok(Loaded::Found(manifest)) => manifest.checkpoint_reason,
            Ok(Loaded::Damaged(error)) => Some(format!(
                "its snapshot record is damaged and cannot be read ({error})"
            )),
            Ok(Loaded::Missing) | Err(_) => None,
        };
        match reason {
            Some(reason) => format!(
                "{} has no complete file checkpoint: {reason}",
                turn_id.as_str()
            ),
            None => format!(
                "{} has no complete file checkpoint, so its files cannot be restored",
                turn_id.as_str()
            ),
        }
    }

    /// The ignored paths the turn's checkpoint recorded, sorted.
    ///
    /// Empty when the checkpoint has no listing: an older record whose absence
    /// from the tree cannot be trusted for ignored paths.
    pub fn ignored(&self, thread_id: &ThreadId, turn_id: &TurnId) -> Vec<String> {
        let Ok(path) = self.manifest_path(thread_id, turn_id) else {
            return Vec::new();
        };
        self.load_manifest(&path)
            .and_then(|manifest| manifest.ignored)
            .unwrap_or_default()
    }

    /// Where one restore journal lives: `<restores>/<restore_id>.<thread>.json`.
    ///
    /// The thread is part of the name so startup recovery can still name it
    /// when the journal itself cannot be read, and show the person which thread
    /// was left alone.
    pub fn restore_journal_path(
        &self,
        thread_id: &ThreadId,
        restore_id: &str,
    ) -> Result<PathBuf, FsError> {
        let thread = safe_component(thread_id.as_str())?;
        Ok(self
            .restores_dir()
            .join(format!("{restore_id}.{thread}.json")))
    }

    /// The complete pre-turn git tree recorded for a turn, when there is one.
    ///
    /// A manifest whose checkpoint is missing, or was recorded before
    /// checkpoints had to cover the whole worktree, answers `None`: a rewind
    /// must refuse it rather than restore a tracked-only subset.
    pub fn checkpoint(&self, thread_id: &ThreadId, turn_id: &TurnId) -> Option<String> {
        let path = self.manifest_path(thread_id, turn_id).ok()?;
        let manifest = self.load_manifest(&path)?;
        (manifest.checkpoint_complete)
            .then_some(manifest.checkpoint)
            .flatten()
    }

    /// Where restore journals live, beside the blobs.
    pub fn restores_dir(&self) -> PathBuf {
        self.root.parent().unwrap_or(&self.root).join("restores")
    }

    fn write_blob(&self, address: &str, bytes: &[u8]) -> Result<(), FsError> {
        let path = self.blob_path(address);
        let _guard = self
            .blob_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let io = |error: std::io::Error| FsError::Io(error.to_string());
        // Older writers could leave a short file at its final address on
        // disk-full. Only reuse a complete backup, and refresh its age so
        // a concurrent sweep cannot remove it before the journal is saved.
        if let Ok(meta) = path.symlink_metadata()
            && meta.is_file()
            && meta.len() == bytes.len() as u64
            && fs::read(&path).map_err(io)? == bytes
            && fs::File::options()
                .append(true)
                .open(&path)
                .and_then(|file| file.set_modified(SystemTime::now()))
                .is_ok()
        {
            return Ok(());
        }
        let Some(parent) = path.parent() else {
            return Err(FsError::Io(format!(
                "{} has no parent folder",
                path.display()
            )));
        };
        fs::create_dir_all(parent).map_err(io)?;
        crate::atomic_file::write_atomic(&path, bytes).map_err(io)?;
        // A restore journal needs a durable name even if the directory
        // flush attempted by write_atomic failed.
        sync_dir(parent).map_err(io)
    }

    fn blob_path(&self, address: &str) -> PathBuf {
        self.root
            .parent()
            .unwrap_or(&self.root)
            .join("blobs")
            .join(&address[..2.min(address.len())])
            .join(address)
    }

    fn manifest_path(&self, thread_id: &ThreadId, turn_id: &TurnId) -> Result<PathBuf, FsError> {
        let thread = safe_component(thread_id.as_str())?;
        let turn = safe_component(turn_id.as_str())?;
        Ok(self.root.join(thread).join(turn).join("manifest.json"))
    }

    /// Where this install's checkpoint refs live in a repository.
    fn refs_prefix(&self) -> String {
        format!("{CHECKPOINT_REFS}{}/", self.install)
    }

    /// The ref that keeps one turn's checkpoint tree alive. Its parts are this
    /// install's id and the manifest's own folder names, which are always
    /// valid ref components.
    fn checkpoint_ref(&self, thread_id: &ThreadId, turn_id: &TurnId) -> Result<String, FsError> {
        Ok(format!(
            "{}{}/{}",
            self.refs_prefix(),
            safe_component(thread_id.as_str())?,
            safe_component(turn_id.as_str())?
        ))
    }

    /// The lock for one manifest's read-change-write.
    fn manifest_lock(&self, path: &Path) -> MutexGuard<'_, ()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        let stripe =
            usize::try_from(hasher.finish() % self.manifest_locks.len() as u64).unwrap_or_default();
        lock(&self.manifest_locks[stripe])
    }

    /// Writes a manifest whole: a temporary file beside it, flushed, renamed
    /// over it, and the folder flushed, so a crash leaves the old manifest or
    /// the new one, never half of one. Owner-only, as every file the daemon
    /// keeps.
    fn save_manifest(&self, path: &Path, manifest: &Manifest) -> Result<(), FsError> {
        let io = |error: std::io::Error| FsError::Io(error.to_string());
        let parent = path
            .parent()
            .ok_or_else(|| FsError::Io(format!("{} has no parent folder", path.display())))?;
        fs::create_dir_all(parent).map_err(io)?;
        let json =
            serde_json::to_vec_pretty(manifest).map_err(|error| FsError::Io(error.to_string()))?;
        let mut staged = tempfile::Builder::new()
            .prefix(".manifest-")
            .suffix(".tmp")
            .tempfile_in(parent)
            .map_err(io)?;
        staged.write_all(&json).map_err(io)?;
        staged.as_file().sync_all().map_err(io)?;
        staged.persist(path).map_err(|error| io(error.error))?;
        sync_dir(parent).map_err(io)
    }

    fn load_manifest(&self, path: &Path) -> Option<Manifest> {
        match self.read_manifest(path) {
            Loaded::Found(manifest) => Some(*manifest),
            Loaded::Missing | Loaded::Damaged(_) => None,
        }
    }

    fn read_manifest(&self, path: &Path) -> Loaded {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
            Err(error) => return Loaded::Damaged(error.to_string()),
        };
        match serde_json::from_slice(&bytes) {
            Ok(manifest) => Loaded::Found(Box::new(manifest)),
            Err(error) => Loaded::Damaged(error.to_string()),
        }
    }

    /// The manifest to change: the one on disk, or a fresh one when there is
    /// none. A damaged one (written by an older daemon that wrote in place)
    /// cannot be read back, so it is replaced, and that is logged.
    fn load_or_fresh(
        &self,
        path: &Path,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Manifest {
        match self.read_manifest(path) {
            Loaded::Found(manifest) => *manifest,
            Loaded::Damaged(error) => {
                tracing::warn!(%error, "a turn's snapshot record was damaged and is replaced");
                Manifest::fresh(workspace.display().to_string(), thread_id, turn_id)
            }
            Loaded::Missing => Manifest::fresh(workspace.display().to_string(), thread_id, turn_id),
        }
    }
}

/// A manifest as read from disk.
enum Loaded {
    Missing,
    /// There, but unreadable or not a manifest; the error says why.
    Damaged(String),
    Found(Box<Manifest>),
}

/// What became of one pre-turn checkpoint (see
/// [`SnapshotStore::capture_turn_checkpoint`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointOutcome {
    /// The complete checkpoint is recorded.
    Recorded,
    /// The capture finished in time and was still being written down when
    /// the prompt went.
    Recording,
    /// The checkout has no commit or could not be captured: no checkpoint.
    Missing,
    /// The checkpoint cannot be complete; the reason is recorded.
    Incomplete(String),
    /// The capture ran out of time, and that is recorded.
    TooSlow,
}

/// Who records a bounded capture's result: the capture while it still may,
/// or the dispatch once it has given up on it.
enum Gate {
    Capturing,
    Recording,
    Abandoned(Arc<()>),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
thread_local! {
    /// Run once by the next `capture` on this thread, between its unlocked
    /// read and its locked merge, so a test can change the manifest there.
    static CAPTURE_SEAM: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Where checkpoint refs live in a repository; each install has its own
/// folder below it.
const CHECKPOINT_REFS: &str = "refs/rein/checkpoints/";

/// This data directory's id, created on first use and kept in
/// [`INSTALL_ID_FILE`]: the namespace of its checkpoint refs, so a daemon with
/// another data directory sharing a repository never prunes this one's refs.
fn install_id(data_dir: &Path) -> Result<String, FsError> {
    let io = |error: std::io::Error| FsError::Io(error.to_string());
    let path = data_dir.join(INSTALL_ID_FILE);
    let valid = |id: &str| {
        id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    let replace = match fs::read_to_string(&path) {
        Ok(id) if valid(id.trim()) => return Ok(id.trim().to_owned()),
        Ok(_) => {
            tracing::warn!("the snapshot install id was damaged and is replaced");
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    let id = hex::encode(rand::random::<[u8; 16]>());
    let mut staged = tempfile::Builder::new()
        .prefix(".install-")
        .suffix(".tmp")
        .tempfile_in(data_dir)
        .map_err(io)?;
    staged.write_all(id.as_bytes()).map_err(io)?;
    staged.as_file().sync_all().map_err(io)?;
    let persisted = if replace {
        staged.persist(&path).map(drop)
    } else {
        staged.persist_noclobber(&path).map(drop)
    };
    match persisted {
        Ok(()) => {
            sync_dir(data_dir).map_err(io)?;
            Ok(id)
        }
        // Another opener of this data directory wrote it first.
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let id = fs::read_to_string(&path).map_err(io)?;
            let id = id.trim();
            if valid(id) {
                Ok(id.to_owned())
            } else {
                Err(FsError::Io("the snapshot install id cannot be read".into()))
            }
        }
        Err(error) => Err(io(error.error)),
    }
}

/// What a capture's entries were read against: the turn's start, and the
/// checkpoint (tree, prefix, ignored listing) whose bases it may use.
#[derive(PartialEq, Eq)]
struct CaptureBasis {
    turn_started: Option<DateTime<Utc>>,
    checkpoint: Option<(String, String, Vec<String>)>,
}

impl CaptureBasis {
    fn of(manifest: &Manifest, workspace: &Path) -> Self {
        let checkpoint = match (
            manifest.checkpoint.as_ref(),
            manifest.checkpoint_prefix.as_ref(),
            manifest.ignored.as_ref(),
        ) {
            (Some(tree), Some(prefix), Some(ignored))
                if manifest.checkpoint_complete && Path::new(&manifest.workspace) == workspace =>
            {
                Some((tree.clone(), prefix.clone(), ignored.clone()))
            }
            _ => None,
        };
        Self {
            turn_started: manifest.turn_opened.then_some(manifest.captured_at),
            checkpoint,
        }
    }
}

/// Where a checkpoint sits in its repository, asked of git before the
/// manifest is locked.
#[derive(Clone, Debug, Default)]
struct CheckpointBinding {
    /// The workspace's path inside the repository (`""` or `sub/`).
    prefix: Option<String>,
    /// The repository's common git directory, which holds its refs.
    git_dir: Option<PathBuf>,
}

impl CheckpointBinding {
    /// Asks git where `root` sits. With a deadline, each git call is killed at
    /// it at the latest, and a call past it answers nothing.
    fn of(root: &Path, deadline: Option<std::time::Instant>) -> Self {
        let limit = || {
            let step = crate::worktrees::git::OBSERVATION_GIT_TIMEOUT;
            match deadline {
                None => Some(step),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    (!left.is_zero()).then(|| left.min(step))
                }
            }
        };
        let git_root = crate::worktrees::git::norm(root);
        let prefix = limit()
            .and_then(|limit| crate::worktrees::git::toplevel_within(&git_root, limit))
            .and_then(|repo| repo.canonicalize().ok())
            .and_then(|repo| root.strip_prefix(repo).ok())
            .and_then(Path::to_str)
            .map(|prefix| {
                if prefix.is_empty() {
                    String::new()
                } else {
                    format!("{}/", prefix.replace('\\', "/"))
                }
            });
        let git_dir =
            limit().and_then(|limit| crate::worktrees::git::common_dir(&git_root, limit).ok());
        Self { prefix, git_dir }
    }
}

/// Points `reference` at the checkpoint tree, so `git gc` keeps the tree and
/// its blobs until the prune deletes the ref with the turn. Failing only costs
/// that protection, so it is logged, never an error.
fn keep_checkpoint(root: &Path, reference: Option<&str>, tree: &str) {
    let Some(reference) = reference else {
        return;
    };
    if let Err(error) = crate::worktrees::git::keep_checkpoint_ref(
        &crate::worktrees::git::norm(root),
        reference,
        tree,
    ) {
        tracing::debug!(%error, "could not keep the checkpoint tree alive with a ref");
    }
}

/// How long after start the first prune runs, and then how often.
const PRUNE_DELAY: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Prunes the store a few minutes after start and once a day after that, off
/// the async workers.
pub fn spawn_pruner(
    store: Arc<SnapshotStore>,
    protected: Vec<ThreadId>,
) -> tokio::task::JoinHandle<()> {
    let protected: HashSet<_> = protected
        .into_iter()
        .filter_map(|id| safe_component(id.as_str()).ok())
        .collect();
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + PRUNE_DELAY, PRUNE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let store = Arc::clone(&store);
            let protected = protected.clone();
            match tokio::task::spawn_blocking(move || {
                store.prune_except(SystemTime::now(), Retention::default(), &protected)
            })
            .await
            {
                Ok(report) if report != PruneReport::default() => tracing::info!(
                    turns = report.turns,
                    blobs = report.blobs,
                    refs = report.refs,
                    "removed turn snapshots past their retention"
                ),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "the snapshot prune stopped"),
            }
        }
    })
}

/// Makes a folder's own entries durable (a file created in it, a rename into
/// it).
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Makes a folder's own entries durable where the platform supports it.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// A file's Unix permission bits, when the platform has them.
#[cfg(unix)]
fn mode_of(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

/// A platform without Unix permission bits has no mode to record.
#[cfg(not(unix))]
fn mode_of(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

/// A crash can strand a private staging file. Only collect our own
/// names after a full grace period, never a journal, another program's
/// temporary file or an attachment in the shared blob directory.
fn prune_abandoned_stage(entry: &fs::DirEntry, name: &str, now: SystemTime, shard: Option<&str>) {
    let Some(stem) = name.strip_suffix(".tmp") else {
        return;
    };
    // write_atomic uses .<destination>.<uuid>.tmp. Older restore
    // journals used <restore>.<thread>.<uuid>.json.tmp.
    let parts: Vec<_> = stem.split('.').collect();
    let ours = match (shard, parts.as_slice()) {
        (Some(shard), ["", target, nonce]) => {
            target.len() == 64
                && target.starts_with(shard)
                && target.bytes().all(|b| b.is_ascii_hexdigit())
                && uuid::Uuid::parse_str(nonce).is_ok()
        }
        (None, ["", restore, thread, "json", nonce] | [restore, thread, nonce, "json"]) => {
            restore
                .strip_prefix("restore_")
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                && !thread.is_empty()
                && uuid::Uuid::parse_str(nonce).is_ok()
        }
        _ => false,
    };
    if ours
        && entry.file_type().is_ok_and(|kind| kind.is_file())
        && entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age >= BLOB_GRACE))
    {
        let _ = fs::remove_file(entry.path());
    }
}

/// Makes an identifier safe as one path component without losing uniqueness.
///
/// Ordinary ids (`th_<uuid>`, `turn_<uuid>`) pass through; anything with a
/// separator or traversal sequence is percent-ish escaped with its BLAKE3 hash.
fn safe_component(value: &str) -> Result<String, FsError> {
    let safe = !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        && value != "."
        && value != "..";
    if safe {
        Ok(value.to_owned())
    } else if value.is_empty() {
        Err(FsError::Invalid("snapshot id is empty".into()))
    } else {
        Ok(format!("x{}", &text::etag(value.as_bytes())[..32]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_components_are_hashed_not_traversed() {
        let value = safe_component("../../etc").unwrap();
        assert!(value.starts_with('x'));
        assert!(!value.contains('/'));
        assert!(safe_component("turn_abc-123").is_ok());
        assert!(safe_component("").is_err());
    }

    #[test]
    fn capture_keeps_the_first_observation() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.txt"), "before").unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        assert_eq!(
            store
                .capture(&workspace, &thread, &turn, &["a.txt".into()])
                .unwrap(),
            1
        );
        fs::write(workspace.join("a.txt"), "after").unwrap();
        assert_eq!(
            store
                .capture(&workspace, &thread, &turn, &["a.txt".into()])
                .unwrap(),
            0
        );
        let entry = store.entry(&thread, &turn, "a.txt").unwrap();
        assert_eq!(
            store.read_blob(entry.blob.as_deref().unwrap()).unwrap(),
            b"before"
        );
    }

    #[test]
    fn abandoned_turns_expire_but_a_held_or_recent_turn_still_defers_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let bytes = store.store_blob(b"held").unwrap();
        let thread = store.root.join("thread");
        let missing = thread.join("missing");
        let empty = thread.join("empty");
        for folder in [&missing, &empty] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(empty.join("manifest.json"), b"").unwrap();
        for folder in [&store.root, &thread] {
            fs::write(folder.join(".DS_Store"), b"x").unwrap();
        }
        let now = SystemTime::now() + std::time::Duration::from_secs(10);
        let later = now + MAX_SNAPSHOT_AGE;
        let retention = Retention {
            blob_grace: std::time::Duration::ZERO,
            ..Default::default()
        };
        assert_eq!(store.prune(now, retention).blobs, 0);
        assert_eq!(
            store
                .prune_except(later, retention, &HashSet::from(["thread".into()]))
                .turns,
            0
        );
        assert!(empty.exists() && missing.exists() && store.read_blob(&bytes).is_some());
        let report = store.prune(later, retention);
        assert_eq!(report.turns, 2);
        assert_eq!(report.blobs, 1);
        assert!(thread.join(".DS_Store").exists());
    }

    #[test]
    fn prune_only_collects_abandoned_snapshot_and_journal_stages() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        fs::create_dir_all(store.restores_dir()).unwrap();
        let address = store.store_blob(b"backup").unwrap();
        let id = uuid::Uuid::now_v7();
        let nonce = uuid::Uuid::now_v7();
        let stages = [
            store
                .restores_dir()
                .join(format!("restore_{id}.th.{nonce}.json.tmp")),
            store
                .restores_dir()
                .join(format!(".restore_{id}.th.json.{}.tmp", nonce.simple())),
            store
                .blob_path(&address)
                .with_file_name(format!(".{address}.{}.tmp", nonce.simple())),
        ];
        let unrelated = store.restores_dir().join("notes.json.tmp");
        fs::write(&unrelated, "").unwrap();
        for path in &stages {
            fs::write(path, "").unwrap();
        }
        let now = SystemTime::now();
        store.prune(now, Retention::default());
        assert!(stages.iter().all(|path| path.exists()));
        store.prune(
            now + BLOB_GRACE + std::time::Duration::from_secs(5),
            Retention::default(),
        );
        assert!(stages.iter().all(|path| !path.exists()));
        assert!(unrelated.exists());
    }

    #[test]
    fn storing_a_backup_repairs_incomplete_and_wrong_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let address = store.store_blob(b"backup").unwrap();
        for damaged in ["back", "broken"] {
            fs::write(store.blob_path(&address), damaged).unwrap();
            assert_eq!(store.store_blob(b"backup").unwrap(), address);
            assert_eq!(store.read_blob(&address).unwrap(), b"backup");
        }
    }

    #[test]
    fn an_unreadable_manifest_defers_the_blob_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let bytes = store.store_blob(b"held").unwrap();
        let turn = store.root.join("held").join("turn");
        fs::create_dir_all(&turn).unwrap();
        fs::write(turn.join("manifest.json"), "{").unwrap();
        let retention = Retention {
            blob_grace: std::time::Duration::ZERO,
            ..Default::default()
        };
        assert_eq!(
            store
                .prune_except(
                    SystemTime::now(),
                    retention,
                    &HashSet::from(["held".to_owned()])
                )
                .blobs,
            0
        );
        assert!(store.read_blob(&bytes).is_some());
        fs::remove_dir_all(turn).unwrap();
        assert_eq!(store.prune(SystemTime::now(), retention).blobs, 1);
    }

    #[test]
    fn prune_keeps_each_threads_newest_turns_and_the_blobs_they_name() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        fs::write(workspace.join("shared.txt"), "same in every turn").unwrap();
        for turn in 0..5 {
            fs::write(workspace.join("own.txt"), format!("turn {turn}")).unwrap();
            store
                .capture(
                    &workspace,
                    &thread,
                    &TurnId::new(format!("turn_{turn:03}")),
                    &["own.txt".into(), "shared.txt".into()],
                )
                .unwrap();
        }
        // An attachment shares the folder under its own file name.
        let attachment = "ab".to_owned() + &"c".repeat(62);
        let attachment_path = dir.path().join("blobs").join("ab").join(&attachment[2..]);
        fs::create_dir_all(attachment_path.parent().unwrap()).unwrap();
        fs::write(&attachment_path, "attachment").unwrap();
        let blob_files = || {
            fs::read_dir(dir.path().join("blobs"))
                .unwrap()
                .flatten()
                .flat_map(|shard| fs::read_dir(shard.path()).unwrap().flatten())
                .count()
        };
        assert_eq!(
            blob_files(),
            7,
            "five own blobs, one shared, one attachment"
        );

        let retention = Retention {
            turns_per_thread: 2,
            max_age: MAX_SNAPSHOT_AGE,
            blob_grace: std::time::Duration::ZERO,
        };
        assert_eq!(
            store.prune_except(
                SystemTime::now(),
                retention,
                &HashSet::from(["th_1".to_owned()])
            ),
            PruneReport::default()
        );
        assert_eq!(blob_files(), 7);
        let report = store.prune(SystemTime::now(), retention);
        assert_eq!(
            report,
            PruneReport {
                turns: 3,
                blobs: 3,
                refs: 0
            }
        );
        for turn in 0..5 {
            let kept = !store
                .entries(&thread, &TurnId::new(format!("turn_{turn:03}")))
                .is_empty();
            assert_eq!(kept, turn >= 3, "turn {turn}");
        }
        let newest = store
            .entry(&thread, &TurnId::new("turn_004"), "shared.txt")
            .unwrap();
        assert!(store.read_blob(newest.blob.as_deref().unwrap()).is_some());
        assert!(attachment_path.exists(), "attachments are never touched");
        assert_eq!(blob_files(), 4);
    }

    #[test]
    fn empty_dispatch_markers_take_no_retention_slot() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        for turn in 0..2 {
            let turn = TurnId::new(format!("turn_{turn:03}"));
            store.open_turn(&workspace, &thread, &turn).unwrap();
            fs::write(workspace.join("own.txt"), format!("{turn}")).unwrap();
            store
                .capture(&workspace, &thread, &turn, &["own.txt".into()])
                .unwrap();
        }
        // Newer chat-only turns: each opened a manifest, no tool named a file.
        for turn in 2..6 {
            store
                .open_turn(&workspace, &thread, &TurnId::new(format!("turn_{turn:03}")))
                .unwrap();
        }
        let retention = Retention {
            turns_per_thread: 2,
            max_age: MAX_SNAPSHOT_AGE,
            blob_grace: std::time::Duration::ZERO,
        };
        assert_eq!(store.prune(SystemTime::now(), retention).turns, 0);
        for turn in 0..2 {
            assert!(
                !store
                    .entries(&thread, &TurnId::new(format!("turn_{turn:03}")))
                    .is_empty()
            );
        }
    }

    #[test]
    fn prune_drops_old_turns_but_keeps_fresh_blobs_and_waits_for_restores() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.txt"), "a").unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        store
            .capture(&workspace, &thread, &turn, &["a.txt".into()])
            .unwrap();
        let later = SystemTime::now() + MAX_SNAPSHOT_AGE + std::time::Duration::from_secs(60);

        // A restore journal on disk holds everything back.
        fs::create_dir_all(store.restores_dir()).unwrap();
        let journal = store.restores_dir().join("r1.th_1.json");
        fs::write(&journal, "{}").unwrap();
        assert_eq!(
            store.prune(later, Retention::default()),
            PruneReport::default()
        );
        fs::remove_file(&journal).unwrap();
        #[cfg(unix)]
        {
            fs::remove_dir(store.restores_dir()).unwrap();
            std::os::unix::fs::symlink(dir.path().join("offline"), store.restores_dir()).unwrap();
            assert_eq!(
                store.prune(later, Retention::default()),
                PruneReport::default()
            );
            fs::remove_file(store.restores_dir()).unwrap();
        }

        fs::create_dir_all(store.restores_dir()).unwrap();
        for name in ["r1.th_1.json.tmp", ".DS_Store"] {
            fs::write(store.restores_dir().join(name), "{}").unwrap();
        }
        // Past the age cap the turn goes. Its blob was written just now, so
        // the grace keeps it for a later prune.
        let report = store.prune(
            SystemTime::now() + MAX_SNAPSHOT_AGE + std::time::Duration::from_secs(60),
            Retention {
                blob_grace: std::time::Duration::from_secs(365 * 24 * 60 * 60),
                ..Retention::default()
            },
        );
        assert_eq!(
            report,
            PruneReport {
                turns: 1,
                blobs: 0,
                refs: 0
            }
        );
        assert!(store.entries(&thread, &turn).is_empty());
        assert!(!dir.path().join("snapshots").join("th_1").exists());
    }

    #[test]
    fn retired_journals_keep_their_backups_until_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        fs::create_dir_all(store.restores_dir()).unwrap();
        let kept = store.store_blob(b"uncommitted").unwrap();
        let other = store.store_blob(b"unrelated").unwrap();
        let aside = store.restores_dir().join("r.th.json.aside");
        let later = SystemTime::now() + MAX_SNAPSHOT_AGE;
        fs::write(&aside, "{").unwrap();
        store.prune(later, Retention::default());
        assert!(store.read_blob(&other).is_some());
        let record = serde_json::json!({
            "restore_id":"r.th", "thread_id":"th", "workspace":"/old",
            "entries":[{"path":"a","backup":{"kind":"file","blob":kept}}]
        });
        fs::write(&aside, record.to_string()).unwrap();
        store.prune(later, Retention::default());
        assert!(store.read_blob(&other).is_none());
        assert!(store.read_blob(&kept).is_some());
        fs::remove_file(aside).unwrap();
        store.prune(later, Retention::default());
        assert!(store.read_blob(&kept).is_none());
    }

    #[test]
    fn turn_changes_reports_a_file_the_turn_created() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");

        // The turn announces a file before it exists, then writes it.
        assert_eq!(
            store
                .capture(&workspace, &thread, &turn, &["notes.txt".into()])
                .unwrap(),
            1
        );
        fs::write(workspace.join("notes.txt"), "hello\n").unwrap();

        let changes = store.turn_changes(&workspace, &thread, &turn);
        assert_eq!(changes.files.len(), 1);
        assert_eq!(changes.files[0].path, "notes.txt");
        assert_eq!(changes.files[0].added, 1);
        assert_eq!(changes.files[0].removed, 0);
        assert!(changes.files[0].before_etag.is_none());
    }

    #[test]
    fn concurrent_captures_for_one_turn_keep_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        for index in 0..8 {
            fs::write(workspace.join(format!("f{index}.txt")), format!("{index}")).unwrap();
        }
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        for round in 0..20 {
            let turn = TurnId::new(format!("turn_{round:03}"));
            let start = Arc::new(std::sync::Barrier::new(8));
            let workers: Vec<_> = (0..8)
                .map(|index| {
                    let (store, workspace, thread, turn, start) = (
                        store.clone(),
                        workspace.clone(),
                        thread.clone(),
                        turn.clone(),
                        Arc::clone(&start),
                    );
                    std::thread::spawn(move || {
                        start.wait();
                        store
                            .capture(&workspace, &thread, &turn, &[format!("f{index}.txt")])
                            .unwrap()
                    })
                })
                .collect();
            for worker in workers {
                assert_eq!(worker.join().unwrap(), 1);
            }
            assert_eq!(store.entries(&thread, &turn).len(), 8, "round {round}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn manifests_are_written_whole_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.txt"), "a").unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        store.open_turn(&workspace, &thread, &turn).unwrap();
        store
            .capture(&workspace, &thread, &turn, &["a.txt".into()])
            .unwrap();
        let manifest = store.manifest_path(&thread, &turn).unwrap();
        let mode = fs::metadata(&manifest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        let names: Vec<String> = fs::read_dir(manifest.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["manifest.json"], "no staging file is left behind");
    }

    #[test]
    fn a_damaged_manifest_is_named_in_the_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        store.open_turn(&workspace, &thread, &turn).unwrap();
        let manifest = store.manifest_path(&thread, &turn).unwrap();
        let bytes = fs::read(&manifest).unwrap();
        fs::write(&manifest, &bytes[..bytes.len() / 2]).unwrap();
        assert!(store.checkpoint(&thread, &turn).is_none());
        let refusal = store.checkpoint_refusal(&thread, &turn);
        assert!(refusal.contains("damaged"), "{refusal}");
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[test]
    fn a_recorded_checkpoint_survives_git_gc_until_its_turn_is_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "rein test"]);
        fs::write(repo.join("tracked.txt"), "tracked\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "fixture"]);
        fs::write(repo.join("notes.txt"), "only in the checkpoint\n").unwrap();
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        let checkpoint = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        store
            .record_checkpoint(&repo, &thread, &turn, &checkpoint.tree, &checkpoint.ignored)
            .unwrap();

        // The turn deletes the untracked file, then git gc runs with no grace.
        fs::remove_file(repo.join("notes.txt")).unwrap();
        git(&repo, &["gc", "-q", "--prune=now"]);
        let changes = crate::worktrees::git::checkpoint_changes(&repo, &checkpoint.tree)
            .expect("the checkpoint tree is still in the repository");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "notes.txt");
        assert_eq!(
            changes[0].value,
            Some(crate::worktrees::git::CheckpointValue::File {
                bytes: b"only in the checkpoint\n".to_vec(),
                executable: false,
            })
        );

        // Pruning the turn hands the tree back to git.
        let report = store.prune(
            SystemTime::now() + MAX_SNAPSHOT_AGE + std::time::Duration::from_secs(60),
            Retention::default(),
        );
        assert_eq!(report.turns, 1);
        assert_eq!(git(&repo, &["for-each-ref", "refs/rein/"]), "");
    }

    fn fake_checkpoint() -> crate::worktrees::git::Checkpoint {
        crate::worktrees::git::Checkpoint {
            tree: "4b825dc642cb6eb9a060e54bf8d69288fbee4904".into(),
            ignored: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_slow_checkpoint_never_holds_the_prompt_and_is_never_recorded_late() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        store.open_turn(&workspace, &thread, &turn).unwrap();
        let started = std::time::Instant::now();
        let outcome = store
            .capture_turn_checkpoint_with(
                workspace,
                thread.clone(),
                turn.clone(),
                std::time::Duration::from_millis(300),
                |_, _| {
                    // A capture that finishes, but only long after the prompt.
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    Ok(Some(fake_checkpoint()))
                },
                |_| panic!("only a capture that ran out of time warms the cache"),
            )
            .await;
        assert_eq!(outcome, CheckpointOutcome::TooSlow);
        assert!(started.elapsed() < std::time::Duration::from_millis(1_500));
        let refusal = store.checkpoint_refusal(&thread, &turn);
        assert!(refusal.contains("took longer"), "{refusal}");
        // The capture finishes after the prompt went: it records nothing.
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        assert!(store.checkpoint(&thread, &turn).is_none());
        assert!(
            store
                .checkpoint_refusal(&thread, &turn)
                .contains("took longer")
        );
    }

    #[tokio::test]
    async fn a_capture_that_ran_out_of_time_records_why_and_warms_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        let (warmed, warm_seen) = std::sync::mpsc::channel();
        let outcome = store
            .capture_turn_checkpoint_with(
                workspace,
                thread.clone(),
                turn.clone(),
                std::time::Duration::from_secs(5),
                |_, _| Err(crate::worktrees::git::CaptureError::TooSlow),
                move |_| {
                    warmed.send(()).unwrap();
                    true
                },
            )
            .await;
        assert_eq!(outcome, CheckpointOutcome::TooSlow);
        warm_seen
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the warm-up ran");
        assert!(
            store
                .checkpoint_refusal(&thread, &turn)
                .contains("took longer")
        );
    }

    #[tokio::test]
    async fn a_worker_that_warms_after_abandonment_clears_its_pause() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        lock(&store.slow).timed_out(&workspace, std::time::Instant::now());
        let (release, wait) = std::sync::mpsc::channel();
        let outcome = store
            .capture_turn_checkpoint_with(
                workspace.clone(),
                ThreadId::new("thread"),
                TurnId::new("late"),
                std::time::Duration::ZERO,
                move |_, _| {
                    wait.recv().unwrap();
                    Err(crate::worktrees::git::CaptureError::TooSlow)
                },
                |_| true,
            )
            .await;
        assert_eq!(outcome, CheckpointOutcome::TooSlow);
        assert!(lock(&store.slow).skip(&workspace, std::time::Instant::now()));
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while lock(&store.slow).0.contains_key(&workspace) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the late warm-up released the pause");
    }

    #[tokio::test]
    async fn two_timeouts_skip_only_this_checkout_until_warm_or_a_timed_retry() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("slow");
        fs::create_dir_all(&ws).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let id = ThreadId::new("thread");
        let budget = std::time::Duration::from_secs(5);
        for turn in ["one", "two"] {
            let outcome = store
                .capture_turn_checkpoint_with(
                    ws.clone(),
                    id.clone(),
                    TurnId::new(turn),
                    budget,
                    |_, _| Err(crate::worktrees::git::CaptureError::TooSlow),
                    |_| false,
                )
                .await;
            assert_eq!(outcome, CheckpointOutcome::TooSlow);
        }
        let turn = TurnId::new("skip");
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = attempts.clone();
        assert_eq!(
            store
                .capture_turn_checkpoint_with(
                    ws.clone(),
                    id.clone(),
                    turn.clone(),
                    budget,
                    move |_, _| {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok(Some(fake_checkpoint()))
                    },
                    |_| false
                )
                .await,
            CheckpointOutcome::TooSlow
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(store.checkpoint(&id, &turn).is_none());
        assert!(store.checkpoint_refusal(&id, &turn).contains("took longer"));
        let now = std::time::Instant::now();
        let mut slow = lock(&store.slow);
        assert!(!slow.skip(dir.path(), now));
        let epoch = slow.0[&ws].warming.clone();
        slow.warmed(&ws, &epoch);
        assert!(!slow.skip(&ws, now));
        slow.timed_out(&ws, now);
        slow.timed_out(&ws, now);
        slow.warmed(&ws, &epoch);
        assert!(slow.skip(&ws, now));
        let retry = now + std::time::Duration::from_secs(121);
        assert!(!slow.skip(&ws, retry));
        assert!(slow.skip(&ws, retry), "only one probe enters");
    }

    #[tokio::test]
    async fn a_checkpoint_in_time_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        let outcome = store
            .capture_turn_checkpoint_with(
                workspace,
                thread.clone(),
                turn.clone(),
                std::time::Duration::from_secs(5),
                |_, _| Ok(Some(fake_checkpoint())),
                |_| panic!("no warm-up"),
            )
            .await;
        assert_eq!(outcome, CheckpointOutcome::Recorded);
        assert_eq!(
            store.checkpoint(&thread, &turn).as_deref(),
            Some(fake_checkpoint().tree.as_str())
        );
    }

    #[test]
    fn prune_sweeps_a_ref_its_manifest_no_longer_stands_behind() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "rein test"]);
        fs::write(repo.join("tracked.txt"), "tracked\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "fixture"]);
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let checkpoint = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        for turn in ["turn_1", "turn_2"] {
            store
                .record_checkpoint(
                    &repo,
                    &thread,
                    &TurnId::new(turn),
                    &checkpoint.tree,
                    &checkpoint.ignored,
                )
                .unwrap();
        }
        let prefix = store.refs_prefix();
        assert_eq!(
            git(
                &repo,
                &["for-each-ref", "--format=%(refname)", "refs/rein/"]
            ),
            format!("{prefix}th_1/turn_1\n{prefix}th_1/turn_2")
        );
        // A later record replaced turn 2's checkpoint: its ref is stray.
        store
            .record_checkpoint_incomplete(&repo, &thread, &TurnId::new("turn_2"), "gone")
            .unwrap();
        let report = store.prune(SystemTime::now(), Retention::default());
        assert_eq!(report.turns, 0);
        assert_eq!(report.refs, 1);
        assert_eq!(
            git(
                &repo,
                &["for-each-ref", "--format=%(refname)", "refs/rein/"]
            ),
            format!("{prefix}th_1/turn_1")
        );
        assert!(store.checkpoint(&thread, &TurnId::new("turn_1")).is_some());
    }

    #[test]
    fn two_installs_sharing_a_repository_prune_only_their_own_refs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "rein test"]);
        fs::write(repo.join("tracked.txt"), "tracked\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "fixture"]);
        let first = SnapshotStore::new(&dir.path().join("data_a")).unwrap();
        let second = SnapshotStore::new(&dir.path().join("data_b")).unwrap();
        assert_ne!(first.install, second.install);
        // The id is kept with the data directory.
        assert_eq!(
            SnapshotStore::new(&dir.path().join("data_a"))
                .unwrap()
                .install,
            first.install
        );
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        let checkpoint = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        for store in [&first, &second] {
            store
                .record_checkpoint(&repo, &thread, &turn, &checkpoint.tree, &checkpoint.ignored)
                .unwrap();
        }
        let refs = || {
            git(
                &repo,
                &["for-each-ref", "--format=%(refname)", "refs/rein/"],
            )
        };
        assert_eq!(refs().lines().count(), 2);
        // Each prune keeps the other install's live ref.
        assert_eq!(first.prune(SystemTime::now(), Retention::default()).refs, 0);
        assert_eq!(
            second.prune(SystemTime::now(), Retention::default()).refs,
            0
        );
        assert_eq!(refs().lines().count(), 2);
        // The first install's turn ages out: only its ref goes.
        let report = first.prune(
            SystemTime::now() + MAX_SNAPSHOT_AGE + std::time::Duration::from_secs(60),
            Retention::default(),
        );
        assert_eq!(report.turns, 1);
        assert_eq!(report.refs, 1);
        assert_eq!(refs(), format!("{}th_1/turn_1", second.refs_prefix()));
        assert!(second.checkpoint(&thread, &turn).is_some());
    }

    #[test]
    fn open_turn_never_waits_on_a_held_manifest_lock() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        let manifest = store.manifest_path(&thread, &turn).unwrap();
        // A capture holds this turn's stripe (as it does while it writes).
        let held = store.manifest_lock(&manifest);
        let (done, opened) = std::sync::mpsc::channel();
        let worker = {
            let (store, workspace, thread, turn) = (
                store.clone(),
                workspace.clone(),
                thread.clone(),
                turn.clone(),
            );
            std::thread::spawn(move || {
                done.send(store.open_turn(&workspace, &thread, &turn))
                    .unwrap();
            })
        };
        opened
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("open_turn finished while the lock was held")
            .unwrap();
        drop(held);
        worker.join().unwrap();
        assert!(store.turn_opened_at(&thread, &turn).is_some());
        // A second open, and one racing a manifest a capture wrote, leave
        // the existing record alone.
        let started = store.turn_opened_at(&thread, &turn);
        store.open_turn(&workspace, &thread, &turn).unwrap();
        assert_eq!(store.turn_opened_at(&thread, &turn), started);
        let names: Vec<String> = fs::read_dir(manifest.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["manifest.json"], "no staging file is left behind");
    }

    #[test]
    fn open_turn_never_replaces_a_manifest_a_capture_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.txt"), "a").unwrap();
        let store = SnapshotStore::new(dir.path()).unwrap();
        let thread = ThreadId::new("th_1");
        let turn = TurnId::new("turn_1");
        store
            .capture(&workspace, &thread, &turn, &["a.txt".into()])
            .unwrap();
        store.open_turn(&workspace, &thread, &turn).unwrap();
        assert!(store.turn_opened_at(&thread, &turn).is_none());
        assert_eq!(store.entries(&thread, &turn).len(), 1);
    }

    fn fixture_repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "rein test"]);
        fs::write(repo.join("tracked.txt"), "tracked\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "fixture"]);
        repo
    }

    #[test]
    fn a_removed_turns_own_ref_goes_even_after_the_install_id_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let repo = fixture_repo(dir.path());
        let data = dir.path().join("data");
        let old = SnapshotStore::new(&data).unwrap();
        let thread = ThreadId::new("th_1");
        let first = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        // Recorded in name order, so turn 3 is the newest.
        for turn in ["turn_1", "turn_2", "turn_3"] {
            old.record_checkpoint(
                &repo,
                &thread,
                &TurnId::new(turn),
                &first.tree,
                &first.ignored,
            )
            .unwrap();
        }
        // Turn 2's ref was moved to another tree since its manifest named it.
        fs::write(repo.join("tracked.txt"), "changed\n").unwrap();
        let other = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        assert_ne!(other.tree, first.tree);
        let old_prefix = old.refs_prefix();
        git(
            &repo,
            &[
                "update-ref",
                &format!("{old_prefix}th_1/turn_2"),
                &other.tree,
            ],
        );

        // The id file is lost: the data directory gets a new id.
        fs::remove_file(data.join(INSTALL_ID_FILE)).unwrap();
        let store = SnapshotStore::new(&data).unwrap();
        assert_ne!(store.refs_prefix(), old_prefix);
        let report = store.prune(
            SystemTime::now(),
            Retention {
                turns_per_thread: 1,
                ..Retention::default()
            },
        );
        assert_eq!(report.turns, 2);
        assert_eq!(report.refs, 1);
        // Turn 1's ref went with its turn; turn 2's, naming another tree, and
        // kept turn 3's stay.
        assert_eq!(
            git(
                &repo,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/rein/"
                ]
            ),
            format!(
                "{old_prefix}th_1/turn_2 {}\n{old_prefix}th_1/turn_3 {}",
                other.tree, first.tree
            )
        );
        assert!(store.checkpoint(&thread, &TurnId::new("turn_3")).is_some());
    }

    /// Runs `seam` inside the next capture on this thread, between its
    /// unlocked read and its locked merge.
    fn at_capture_seam(seam: impl FnOnce() + 'static) {
        CAPTURE_SEAM.with(|slot| *slot.borrow_mut() = Some(Box::new(seam)));
    }

    #[test]
    fn a_checkpoint_replaced_mid_capture_drops_the_base_read_against_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let repo = fixture_repo(dir.path()).canonicalize().unwrap();
        fs::write(repo.join("other.txt"), "other\n").unwrap();
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        let checkpoint = crate::worktrees::git::checkpoint_commit(&repo)
            .unwrap()
            .unwrap();
        // Read against a checkpoint, an entry takes its base.
        let control = TurnId::new("turn_0");
        store
            .record_checkpoint(
                &repo,
                &thread,
                &control,
                &checkpoint.tree,
                &checkpoint.ignored,
            )
            .unwrap();
        store
            .capture(&repo, &thread, &control, &["tracked.txt".into()])
            .unwrap();
        assert!(
            store
                .entry(&thread, &control, "tracked.txt")
                .unwrap()
                .authoritative
        );

        let turn = TurnId::new("turn_1");
        store
            .record_checkpoint(&repo, &thread, &turn, &checkpoint.tree, &checkpoint.ignored)
            .unwrap();
        {
            let (store, repo, thread, turn) =
                (store.clone(), repo.clone(), thread.clone(), turn.clone());
            at_capture_seam(move || {
                fs::write(repo.join("other.txt"), "changed\n").unwrap();
                let replaced = crate::worktrees::git::checkpoint_commit(&repo)
                    .unwrap()
                    .unwrap();
                store
                    .record_checkpoint(&repo, &thread, &turn, &replaced.tree, &replaced.ignored)
                    .unwrap();
            });
        }
        assert_eq!(
            store
                .capture(&repo, &thread, &turn, &["tracked.txt".into()])
                .unwrap(),
            1
        );
        let entry = store.entry(&thread, &turn, "tracked.txt").unwrap();
        assert!(!entry.authoritative, "a base from the replaced checkpoint");
        assert_eq!(
            store.read_blob(entry.blob.as_deref().unwrap()).unwrap(),
            b"tracked\n"
        );
    }

    #[test]
    fn a_turn_start_changed_mid_capture_drops_the_pre_turn_claim() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("ws")).unwrap();
        let workspace = dir.path().join("ws").canonicalize().unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        for name in ["a.txt", "b.txt"] {
            let path = workspace.join(name);
            fs::write(&path, "before").unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let store = SnapshotStore::new(&dir.path().join("data")).unwrap();
        let thread = ThreadId::new("th_1");
        // Against an unchanged start, a file older than it is pre-turn.
        let control = TurnId::new("turn_0");
        store.open_turn(&workspace, &thread, &control).unwrap();
        store
            .capture(&workspace, &thread, &control, &["a.txt".into()])
            .unwrap();
        assert!(store.entry(&thread, &control, "a.txt").unwrap().pre_turn);

        let turn = TurnId::new("turn_1");
        store.open_turn(&workspace, &thread, &turn).unwrap();
        let started = store.turn_opened_at(&thread, &turn).unwrap();
        {
            let (store, workspace, thread, turn) = (
                store.clone(),
                workspace.clone(),
                thread.clone(),
                turn.clone(),
            );
            // The turn's record is pruned and the turn opened again.
            at_capture_seam(move || {
                let manifest = store.manifest_path(&thread, &turn).unwrap();
                fs::remove_file(&manifest).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(5));
                store.open_turn(&workspace, &thread, &turn).unwrap();
            });
        }
        store
            .capture(&workspace, &thread, &turn, &["b.txt".into()])
            .unwrap();
        assert_ne!(store.turn_opened_at(&thread, &turn), Some(started));
        let entry = store.entry(&thread, &turn, "b.txt").unwrap();
        assert!(!entry.pre_turn, "a pre-turn claim against the old start");
        assert!(entry.blob.is_some());
    }
}
