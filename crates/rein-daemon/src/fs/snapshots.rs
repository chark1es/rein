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

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
}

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
        Ok(Self {
            root,
            blob_lock: Arc::new(Mutex::new(())),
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
        let mut report = PruneReport::default();
        let journals = fs::read_dir(self.restores_dir())
            .map(|entries| entries.flatten().next().is_some())
            .unwrap_or(false);
        if journals {
            return report;
        }
        let Ok(threads) = fs::read_dir(&self.root) else {
            return report;
        };
        let cutoff: DateTime<Utc> = DateTime::<Utc>::from(now)
            - chrono::Duration::from_std(retention.max_age).unwrap_or_default();
        let mut referenced: HashSet<String> = HashSet::new();
        for thread in threads.flatten() {
            let thread_dir = thread.path();
            let Ok(turns) = fs::read_dir(&thread_dir) else {
                continue;
            };
            let mut kept: Vec<(DateTime<Utc>, String, PathBuf, Option<Manifest>)> = turns
                .flatten()
                .filter(|turn| turn.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|turn| {
                    let manifest = self.load_manifest(&turn.path().join("manifest.json"));
                    let captured = manifest
                        .as_ref()
                        .map(|manifest| manifest.captured_at)
                        .or_else(|| {
                            turn.metadata()
                                .and_then(|meta| meta.modified())
                                .ok()
                                .map(DateTime::<Utc>::from)
                        })
                        .unwrap_or(DateTime::<Utc>::MIN_UTC);
                    let name = turn.file_name().to_string_lossy().into_owned();
                    (captured, name, turn.path(), manifest)
                })
                .collect();
            // Newest first; turn ids are time-ordered, so they break a tie.
            kept.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
            // A turn's marker with nothing captured yet (every turn opens one
            // at dispatch) holds no blobs and takes no slot: a long chat must
            // not push out the last turns that changed files.
            let mut slots = 0;
            for (captured, _, path, manifest) in kept {
                let empty = manifest.as_ref().is_some_and(|manifest| {
                    manifest.files.is_empty() && manifest.checkpoint.is_none()
                });
                let index = slots;
                if !empty {
                    slots += 1;
                }
                if index < retention.turns_per_thread && captured >= cutoff {
                    if let Some(manifest) = manifest {
                        referenced
                            .extend(manifest.files.into_values().filter_map(|entry| entry.blob));
                    }
                    continue;
                }
                match fs::remove_dir_all(&path) {
                    Ok(()) => report.turns += 1,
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
        report.blobs = self.prune_blobs(&referenced, now, retention.blob_grace);
        report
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
    /// observation selects the path, the checkpoint supplies its base. Returns the number of new entries.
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
        let mut manifest = self.load_manifest(&manifest_path).unwrap_or_else(|| {
            Manifest::fresh(workspace.display().to_string(), thread_id, turn_id)
        });
        let mut added = 0;
        let turn_started = manifest.turn_opened.then_some(manifest.captured_at);
        for raw in paths {
            let Ok(relative) = normalize_relative(raw) else {
                continue;
            };
            if relative.as_os_str().is_empty() {
                continue;
            }
            let rel = relative_of(workspace, &workspace.join(&relative));
            if manifest.files.contains_key(&rel) {
                continue;
            }
            let mut entry = self.capture_one(workspace, &rel, turn_started)?;
            if !entry.skipped
                && let Some(tree) = manifest.checkpoint.as_deref()
                && let Some(prefix) = manifest.checkpoint_prefix.as_deref()
                && let Some(ignored) = manifest.ignored.as_deref()
                && manifest.checkpoint_complete
                && Path::new(&manifest.workspace) == workspace
                && let Some(base) =
                    checkpoint::lookup(workspace, tree, prefix, ignored, &rel, MAX_SNAPSHOT_BYTES)
            {
                entry.authoritative = true;
                entry.pre_turn = true;
                entry.existed = base.is_some();
                entry.size_bytes = base.as_ref().map_or(0, |bytes| bytes.len() as u64);
                entry.blob = base
                    .as_deref()
                    .map(|bytes| self.store_blob(bytes))
                    .transpose()?;
                entry.etag.clone_from(&entry.blob);
            }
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
    pub fn open_turn(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Result<(), FsError> {
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        if manifest_path.exists() {
            return Ok(());
        }
        let root = workspace
            .canonicalize()
            .map_err(|error| FsError::Io(error.to_string()))?;
        let mut manifest = Manifest::fresh(root.display().to_string(), thread_id, turn_id);
        manifest.turn_opened = true;
        self.save_manifest(&manifest_path, &manifest)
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
    /// that is authoritative.
    pub fn record_checkpoint(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        commit: &str,
        ignored: &[String],
    ) -> Result<(), FsError> {
        let manifest_path = self.manifest_path(thread_id, turn_id)?;
        let mut manifest = self.load_manifest(&manifest_path).unwrap_or_else(|| {
            Manifest::fresh(workspace.display().to_string(), thread_id, turn_id)
        });
        let root = workspace
            .canonicalize()
            .map_err(|error| FsError::Io(error.to_string()))?;
        manifest.workspace = root
            .to_str()
            .ok_or_else(|| FsError::Invalid("workspace is not UTF-8".into()))?
            .to_owned();
        manifest.checkpoint_prefix =
            crate::worktrees::git::toplevel(&crate::worktrees::git::norm(&root))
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
        manifest.checkpoint = Some(commit.to_owned());
        // The capture stages the whole worktree in git, untracked files
        // included, so a recorded checkpoint is complete by construction.
        manifest.checkpoint_complete = true;
        manifest.ignored = Some(ignored.to_vec());
        manifest.checkpoint_reason = None;
        self.save_manifest(&manifest_path, &manifest)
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
        let mut manifest = self.load_manifest(&manifest_path).unwrap_or_else(|| {
            Manifest::fresh(workspace.display().to_string(), thread_id, turn_id)
        });
        manifest.checkpoint = None;
        manifest.checkpoint_complete = false;
        manifest.ignored = None;
        manifest.checkpoint_reason = Some(reason.to_owned());
        self.save_manifest(&manifest_path, &manifest)
    }

    /// Why a turn's files cannot be restored, naming the recorded reason when
    /// the checkpoint itself could not be taken.
    pub fn checkpoint_refusal(&self, thread_id: &ThreadId, turn_id: &TurnId) -> String {
        let reason = self
            .manifest_path(thread_id, turn_id)
            .ok()
            .and_then(|path| self.load_manifest(&path))
            .and_then(|manifest| manifest.checkpoint_reason);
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
        if path.exists() {
            // Reused: its age restarts, so a prune keeps it until the
            // manifest that names it again is on disk.
            if let Ok(file) = fs::File::options().append(true).open(&path) {
                let _ = file.set_modified(SystemTime::now());
            }
            return Ok(());
        }
        let Some(parent) = path.parent() else {
            return Err(FsError::Io(format!(
                "{} has no parent folder",
                path.display()
            )));
        };
        fs::create_dir_all(parent).map_err(|error| FsError::Io(error.to_string()))?;
        // A restore journal names these bytes as its way back, so they must be
        // on disk before the journal can be written.
        let mut file = fs::File::create(&path).map_err(|error| FsError::Io(error.to_string()))?;
        file.write_all(bytes)
            .map_err(|error| FsError::Io(error.to_string()))?;
        file.sync_all()
            .map_err(|error| FsError::Io(error.to_string()))?;
        drop(file);
        sync_dir(parent).map_err(|error| FsError::Io(error.to_string()))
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

    fn save_manifest(&self, path: &Path, manifest: &Manifest) -> Result<(), FsError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| FsError::Io(error.to_string()))?;
        }
        let json =
            serde_json::to_vec_pretty(manifest).map_err(|error| FsError::Io(error.to_string()))?;
        fs::write(path, json).map_err(|error| FsError::Io(error.to_string()))
    }

    fn load_manifest(&self, path: &Path) -> Option<Manifest> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

/// How long after start the first prune runs, and then how often.
const PRUNE_DELAY: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Prunes the store a few minutes after start and once a day after that, off
/// the async workers.
pub fn spawn_pruner(store: Arc<SnapshotStore>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + PRUNE_DELAY, PRUNE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let store = Arc::clone(&store);
            match tokio::task::spawn_blocking(move || {
                store.prune(SystemTime::now(), Retention::default())
            })
            .await
            {
                Ok(report) if report != PruneReport::default() => tracing::info!(
                    turns = report.turns,
                    blobs = report.blobs,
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
        let report = store.prune(SystemTime::now(), retention);
        assert_eq!(report, PruneReport { turns: 3, blobs: 3 });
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

        // Past the age cap the turn goes. Its blob was written just now, so
        // the grace keeps it for a later prune.
        let report = store.prune(
            SystemTime::now() + MAX_SNAPSHOT_AGE + std::time::Duration::from_secs(60),
            Retention {
                blob_grace: std::time::Duration::from_secs(365 * 24 * 60 * 60),
                ..Retention::default()
            },
        );
        assert_eq!(report, PruneReport { turns: 1, blobs: 0 });
        assert!(store.entries(&thread, &turn).is_empty());
        assert!(!dir.path().join("snapshots").join("th_1").exists());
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
}
