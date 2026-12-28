//! Pushing and pulling the registry through `rein-connect`.
//!
//! The daemon owns the local registry; connect stores an envelope-encrypted
//! copy for the same user. A push includes each skill's full bundle and version
//! vector, so the server can compare causality instead of guessing from a
//! timestamp alone. Concurrent edits are applied last-writer-wins and leave a
//! conflict row on the relay; a daemon whose push loses also records a local
//! conflict pointing at its rejected bundle, so the user can restore it. A
//! stale entry that has already been dominated is rejected and also surfaced as
//! a conflict (ADR-035).
//!
//! Each entry also carries the skill's shared on/off choice (ADR-135), when
//! someone has made one. It is separate from the content: switching a skill
//! does not make a new version, and the latest switch wins.
//!
//! Secrets are scanned before the first byte leaves the machine. A skill with
//! a finding stays on this machine; every other skill still syncs, and the
//! status names the one held back and the file and line to fix (ADR-135).

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::Utc;
use rein_protocol::{
    SkillEnablement, SkillSyncAck, SkillSyncConflict, SkillSyncEntry, SkillSyncPull,
    SkillSyncPullResponse, SkillSyncPush, SkillSyncPushResponse, SkillSyncState, SkillSyncStatus,
    SkillVersionVector,
};
use serde::{Deserialize, Serialize};

use crate::error::SkillError;
use crate::model::SkillBundle;
use crate::secret::scan_bundle;
use crate::store::{Registry, SkillRecord, SyncStamp};

/// The `skill_state` key holding the skills the secret scanner kept back at
/// the last push, so a sync that only pulls can still say so.
const BLOCKED_KEY: &str = "sync_blocked";

/// The `skill_state` key set while the relay says it does not store on/off
/// choices (a relay from before ADR-135). Choices made meanwhile wait here:
/// they are not marked sent, and go out once a relay that stores them
/// answers.
pub const RELAY_WITHOUT_ENABLEMENT_KEY: &str = "sync_relay_without_enablement";

/// Prefix of a pushed fingerprint that covers content only: the relay that
/// took the push dropped the on/off choices ([`pushed_fingerprint`]).
const CONTENT_ONLY: &str = "content:";

/// The account's "Sync skills and MCP servers" switch as rein-connect has
/// it (ADR-135); shared with MCP sync (ADR-136).
pub use rein_protocol::library_sync::LibrarySwitch;

/// The small API the daemon implements on top of its connect client.
///
/// Every request names the Connect session it belongs to (ADR-135): the one
/// [`Self::session`] returned when the sync started. The API sends it only
/// while that session is still the one signed in, and refreshes and retries
/// it only as that session; once another session is signed in (or none),
/// the request fails with [`SkillError::SessionChanged`] and nothing goes
/// out under the new one.
#[async_trait]
pub trait SkillSyncApi: Send + Sync {
    /// The Connect session signed in right now, re-read each time (`reind
    /// login` and `reind logout` run in another process while the daemon
    /// keeps serving); `None` when signed out. Two values are equal exactly
    /// when they are the same session: the same account on the same
    /// rein-connect, as the same device. All of the daemon's sync state
    /// belongs to one session; another one starts it over.
    fn session(&self) -> Option<String> {
        Some(String::new())
    }

    /// Publishes local entries as `session` and returns the server's
    /// decisions. `revision` is the switch revision the daemon just read as
    /// on (ADR-135): rein-connect refuses the push before reading it unless
    /// the switch is still on at exactly that revision, and stores nothing
    /// from it once the switch moved.
    async fn push(
        &self,
        session: &str,
        request: SkillSyncPush,
        revision: Option<i64>,
    ) -> Result<SkillSyncPushResponse, SkillError>;

    /// Reads entries changed since a cursor, as `session`.
    async fn pull(
        &self,
        session: &str,
        request: SkillSyncPull,
    ) -> Result<SkillSyncPullResponse, SkillError>;

    /// The account's "Sync skills and MCP servers" switch as rein-connect
    /// has it right now (ADR-135), read as `session`. Asked before anything
    /// is built or sent while the daemon does not know the switch is on,
    /// and once per sync after preparing, whose push then carries the
    /// revision. A connect that predates the switch always syncs.
    async fn library_sync(&self, _session: &str) -> Result<LibrarySwitch, SkillError> {
        Ok(LibrarySwitch::ALWAYS_ON)
    }
}

/// What one sync did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncReport {
    /// Status for the UI and the transient event.
    pub status: SkillSyncStatus,
    /// Skill ids whose local copy was replaced by a remote version.
    pub applied: Vec<String>,
    /// Skill ids whose on/off choice here changed to follow another
    /// machine's: they are placed again.
    pub switched: Vec<String>,
    /// Skill ids whose on/off choice here is, after the pull, exactly the
    /// relay's: nothing of it is left to push.
    pub choices_synced: Vec<String>,
    /// Whether the relay holds this machine's on/off choices after the
    /// sync: it stored the ones just pushed, or already had them. False
    /// while every relay answering said it drops them.
    pub choices_on_relay: bool,
    /// The relay now stores on/off choices where it did not before: the
    /// choices that waited go out with the next sync, which should run now.
    pub resend_choices: bool,
}

/// A skill the secret scanner kept on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedSkill {
    /// The skill's name.
    pub name: String,
    /// What the scanner found, as a sentence.
    pub message: String,
    /// The file and line to fix.
    pub hint: Option<String>,
}

/// What a push sends, and what it holds back.
#[derive(Clone, Debug, Default)]
pub struct Built {
    /// Every row that may leave the machine, tombstones included.
    pub entries: Vec<SkillSyncEntry>,
    /// Rows the secret scanner kept back.
    pub blocked: Vec<BlockedSkill>,
}

/// Builds the push payload. A skill holding something that looks like a
/// secret is left out and listed in [`Built::blocked`]; the rest go.
pub async fn build_entries(registry: &Registry, machine_id: &str) -> Result<Built, SkillError> {
    let enablements = registry.enablements().await?;
    let mut built = Built::default();
    for record in registry.list_for_sync().await? {
        let (manifest, files) = if record.deleted {
            (record.manifest.clone(), Vec::new())
        } else {
            let bundle = registry.bundle(&record.version).await?;
            let findings = scan_bundle(&bundle);
            if !findings.is_empty() {
                let proto = SkillError::Secrets(findings).into_proto();
                built.blocked.push(BlockedSkill {
                    name: record.name.clone(),
                    message: proto.message,
                    hint: proto.hint,
                });
                continue;
            }
            (bundle.manifest.clone(), bundle.wire_files())
        };
        if wire_size(&files) > MAX_ENTRY_BYTES {
            built.blocked.push(BlockedSkill {
                name: record.name.clone(),
                message: "This skill is too large to sync".to_owned(),
                hint: Some("A skill may hold about 10 MB of files to sync".to_owned()),
            });
            continue;
        }
        let mut vector = SkillVersionVector::default();
        vector.clocks.insert(machine_id.to_owned(), record.revision);
        built.entries.push(SkillSyncEntry {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            description: record.description.clone(),
            version: record.version.clone(),
            manifest,
            files,
            vector,
            updated_at: record.updated_at,
            deleted: record.deleted,
            expected_etag: None,
            enabled: if record.deleted {
                None
            } else {
                enablements.get(&record.id).cloned()
            },
        });
    }
    Ok(built)
}

/// The largest skill a sync sends, as its files are written in the request:
/// rein-connect takes 16 MiB, everything around them included.
const MAX_ENTRY_BYTES: usize = 14 * 1024 * 1024;

/// The most one push carries, unless a single skill is larger. Everything went
/// in one request, so past the relay's limit nothing synced at all.
const MAX_PUSH_BYTES: usize = 4 * 1024 * 1024;

fn wire_size(files: &[rein_protocol::SkillBundleFile]) -> usize {
    files
        .iter()
        .map(|file| file.path.len() + file.content.len() + 64)
        .sum()
}

/// The answer to a push that did not go out.
fn nothing_pushed() -> SkillSyncPushResponse {
    SkillSyncPushResponse {
        accepted: Vec::new(),
        rejected: Vec::new(),
        conflicts: Vec::new(),
        etag: None,
        server_time: Utc::now(),
        enablement: false,
    }
}

/// Splits `entries` into pushes of at most [`MAX_PUSH_BYTES`], in order.
fn batches(entries: &[SkillSyncEntry]) -> Vec<Vec<SkillSyncEntry>> {
    let mut out: Vec<Vec<SkillSyncEntry>> = vec![Vec::new()];
    let mut size = 0;
    for entry in entries {
        let own = wire_size(&entry.files) + 1024;
        if size + own > MAX_PUSH_BYTES && !out.last().is_some_and(Vec::is_empty) {
            out.push(Vec::new());
            size = 0;
        }
        size += own;
        if let Some(batch) = out.last_mut() {
            batch.push(entry.clone());
        }
    }
    out
}

/// When a sync pushes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Push {
    /// Always.
    Always,
    /// Never: the sync only pulls.
    Never,
    /// Only when the registry's fingerprint differs from this one (the one
    /// recorded after the last successful push).
    IfChangedFrom(Option<String>),
}

/// What a sync read from the registry before it went to the network.
///
/// Taken under the caller's lock, so it is one consistent state: exactly
/// these entries are pushed, and [`Prepared::fingerprint`] is what the
/// caller records as pushed once the push succeeds.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// The entries to push; empty when [`Self::push`] is false.
    pub entries: Vec<SkillSyncEntry>,
    /// Whether to push them.
    pub push: bool,
    /// A digest of every row at the snapshot (see [`fingerprint_of`]),
    /// including the ones the scanner held back.
    pub fingerprint: String,
    /// Every row at the snapshot, so the finish can tell what changed here
    /// while the network call was out.
    pub stamps: BTreeMap<String, SyncStamp>,
    /// Each live row's local revision at the snapshot.
    pub revisions: BTreeMap<String, i64>,
    /// The pull cursor.
    pub cursor: Option<String>,
    /// Skills the secret scanner keeps on this machine.
    pub blocked: Vec<BlockedSkill>,
    /// The last relay answer said it drops on/off choices
    /// ([`RELAY_WITHOUT_ENABLEMENT_KEY`]).
    pub relay_without_enablement: bool,
    /// Whether the relay had this machine's choices before this sync (the
    /// recorded push covered them).
    pub choices_were_on_relay: bool,
}

/// A digest of what a push of these rows carries: id, local revision,
/// version, tombstone and the on/off choice. It equals
/// [`Registry::sync_fingerprint`] for the same registry state.
pub fn fingerprint_of(stamps: &BTreeMap<String, SyncStamp>) -> String {
    let mut hasher = blake3::Hasher::new();
    for (id, stamp) in stamps {
        hasher.update(
            format!(
                "{id}\0{}\0{}\0{}\0{}\n",
                stamp.revision,
                stamp.version,
                i64::from(stamp.deleted),
                stamp.choice.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
    }
    hasher.finalize().to_hex().to_string()
}

/// Step 1, under the caller's lock: snapshot the registry. The bundles are
/// read and scanned only when the sync pushes; a sync that only pulls (the
/// usual one, after another machine's change) reads no bundle.
pub async fn prepare(
    registry: &Registry,
    machine_id: &str,
    cursor: Option<String>,
    push: Push,
) -> Result<Prepared, SkillError> {
    let stamps = registry.sync_stamps().await?;
    let fingerprint = fingerprint_of(&stamps);
    let relay_without_enablement = registry
        .state(RELAY_WITHOUT_ENABLEMENT_KEY)
        .await?
        .is_some();
    let (push, choices_were_on_relay) = match push {
        Push::Always => (true, true),
        Push::Never => (false, true),
        Push::IfChangedFrom(pushed) => {
            let choices_were_on_relay = !pushed
                .as_deref()
                .is_some_and(|pushed| pushed.starts_with(CONTENT_ONLY));
            (
                push_due(&stamps, pushed.as_deref(), relay_without_enablement),
                choices_were_on_relay,
            )
        }
    };
    let (entries, blocked) = if push {
        let built = build_entries(registry, machine_id).await?;
        registry
            .set_state(BLOCKED_KEY, &serde_json::to_string(&built.blocked)?)
            .await?;
        (built.entries, built.blocked)
    } else {
        let blocked = registry
            .state(BLOCKED_KEY)
            .await?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        (Vec::new(), blocked)
    };
    let revisions = stamps
        .iter()
        .filter(|(_, stamp)| !stamp.deleted)
        .map(|(id, stamp)| (id.clone(), stamp.revision))
        .collect();
    Ok(Prepared {
        entries,
        push,
        fingerprint,
        stamps,
        revisions,
        cursor,
        blocked,
        relay_without_enablement,
        choices_were_on_relay,
    })
}

/// Whether a registry with these rows has something the relay does not:
/// its fingerprint differs from `pushed`, the one recorded after the last
/// sync. A relay that drops on/off choices is compared on content only, so
/// a switch does not send every bundle again to be dropped again.
pub fn push_due(
    stamps: &BTreeMap<String, SyncStamp>,
    pushed: Option<&str>,
    relay_without_enablement: bool,
) -> bool {
    let current = if relay_without_enablement {
        content_only_fingerprint(stamps)
    } else {
        fingerprint_of(stamps)
    };
    pushed != Some(current.as_str())
}

/// [`fingerprint_of`] without the on/off choices, marked as such: what a
/// relay that drops them holds.
fn content_only_fingerprint(stamps: &BTreeMap<String, SyncStamp>) -> String {
    let content: BTreeMap<String, SyncStamp> = stamps
        .iter()
        .map(|(id, stamp)| {
            (
                id.clone(),
                SyncStamp {
                    choice: None,
                    ..stamp.clone()
                },
            )
        })
        .collect();
    format!("{CONTENT_ONLY}{}", fingerprint_of(&content))
}

/// What the relay holds of this registry after a sync, as the fingerprint
/// the next sync compares with (ADR-135).
///
/// Content (revision, version, tombstone) and the on/off choice are
/// tracked on their own. For each row the snapshot's part is what was
/// pushed, unless the pull replaced that part (content `applied`, or a
/// choice that after the pull is exactly the relay's, `choices_synced`), in
/// which case the part as it is now came from the relay. `now` is read
/// right after the pull was applied, before anything is placed. A part
/// that changed here while the network call was out, or while placing, is
/// neither, so the fingerprint differs from the registry's and the next
/// sync pushes it: a switch made during a content pull, or an edit made
/// during an on/off pull, is never marked as sent.
///
/// When the relay does not hold the choices (`choices_on_relay` false: it
/// dropped them, or never had them), only content is recorded, so every
/// choice is still unsent once a relay that stores them answers.
pub fn pushed_fingerprint(
    prepared: &Prepared,
    now: &BTreeMap<String, SyncStamp>,
    applied: &[String],
    choices_synced: &[String],
    choices_on_relay: bool,
) -> String {
    let ids: std::collections::BTreeSet<&String> =
        prepared.stamps.keys().chain(now.keys()).collect();
    let mut known = BTreeMap::new();
    for id in ids {
        let before = prepared.stamps.get(id);
        let after = now.get(id);
        let content = if applied.contains(id) { after } else { before };
        let Some(content) = content else { continue };
        let choice = if choices_synced.contains(id) {
            after.and_then(|stamp| stamp.choice.clone())
        } else {
            before.and_then(|stamp| stamp.choice.clone())
        };
        known.insert(
            id.clone(),
            SyncStamp {
                choice,
                ..content.clone()
            },
        );
    }
    if choices_on_relay {
        fingerprint_of(&known)
    } else {
        content_only_fingerprint(&known)
    }
}

/// What the relay answered.
#[derive(Debug)]
pub struct Exchanged {
    /// The push answer (empty when nothing was pushed).
    pub push: SkillSyncPushResponse,
    /// The pull answer.
    pub pull: SkillSyncPullResponse,
    /// Whether the entries were pushed.
    pub pushed: bool,
    /// Whether [`Self::pull`] is the relay's answer, to be applied; false
    /// once it was dropped ([`Self::push_only`]).
    pub pulled: bool,
    /// What stopped the pull after the relay accepted the push: a switch
    /// notice before it went out, the relay refusing it, the network. The
    /// push is still recorded ([`Self::pulled`] is false, so only it is),
    /// and the sync then ends as this says.
    pub pull_stopped: Option<SkillError>,
}

impl Exchanged {
    /// Whether the pull answer was served under the switch at exactly
    /// `revision`, the one the daemon read for this sync (ADR-135). `Err`
    /// carries the switch it was served under instead, when it named one:
    /// the caller drops the whole answer and ends as that switch says. A
    /// relay from before the switch names none, and the daemon read none
    /// from it either.
    pub fn served_under(&self, revision: Option<i64>) -> Result<(), Option<LibrarySwitch>> {
        match &self.pull.library_sync {
            Some(served) if served.library_sync && Some(served.revision) == revision => Ok(()),
            Some(served) => Err(Some(LibrarySwitch {
                on: served.library_sync,
                revision: Some(served.revision),
            })),
            None if revision.is_none() => Ok(()),
            None => Err(None),
        }
    }

    /// This exchange with its pull answer dropped: only what the push did
    /// is recorded by [`finish`] (rejections as conflicts, what the relay
    /// stores), and the pull cursor stays where it was. The push was
    /// stored under the revision the sync read, so it is not sent again.
    pub fn push_only(self) -> Self {
        Self {
            pull: no_pull(&self.push),
            pulled: false,
            ..self
        }
    }
}

/// The pull answer of an exchange whose pull was dropped or never made:
/// nothing to apply, and the relay's handling of choices as its push
/// answer said.
fn no_pull(push: &SkillSyncPushResponse) -> SkillSyncPullResponse {
    SkillSyncPullResponse {
        entries: Vec::new(),
        conflicts: Vec::new(),
        etag: None,
        server_time: push.server_time,
        enablement: push.enablement,
        library_sync: None,
    }
}

/// Step 2, without any lock: only network I/O. Pushes the snapshot when it
/// says so, then pulls.
///
/// Every request goes out as `session`, the Connect session the sync
/// started with (ADR-135): once another one is signed in, the API refuses
/// to send it ([`SkillError::SessionChanged`]).
///
/// The push carries `revision`, the switch revision the caller read as on
/// right before (ADR-135): rein-connect refuses it unless the switch is on
/// at exactly that revision. `still_on` is asked right before each request,
/// with nothing awaited in between: a switch notice since the caller's read
/// ends the sync as [`SkillError::SyncOff`] before anything leaves.
///
/// Once the relay accepted the push, the exchange is `Ok` however the pull
/// ends: a pull that did not go out or failed is
/// [`Exchanged::pull_stopped`], so the caller still records the push and
/// the next sync does not send it again.
pub async fn exchange(
    api: &dyn SkillSyncApi,
    session: &str,
    prepared: &Prepared,
    revision: Option<i64>,
    still_on: &(dyn Fn() -> bool + Sync),
) -> Result<Exchanged, SkillError> {
    let go = || {
        if still_on() {
            Ok(())
        } else {
            Err(SkillError::SyncOff)
        }
    };
    let answer = if prepared.push {
        let mut whole: Option<SkillSyncPushResponse> = None;
        for entries in batches(&prepared.entries) {
            go()?;
            let answer = api
                .push(session, SkillSyncPush { entries }, revision)
                .await?;
            whole = Some(match whole {
                None => answer,
                Some(mut whole) => {
                    whole.accepted.extend(answer.accepted);
                    whole.rejected.extend(answer.rejected);
                    whole.conflicts.extend(answer.conflicts);
                    whole.etag = answer.etag.or(whole.etag);
                    whole.server_time = answer.server_time;
                    whole.enablement &= answer.enablement;
                    whole
                }
            });
        }
        whole.unwrap_or_else(nothing_pushed)
    } else {
        nothing_pushed()
    };
    let pull = match go() {
        Ok(()) => {
            api.pull(
                session,
                SkillSyncPull {
                    since: prepared.cursor.clone(),
                },
            )
            .await
        }
        Err(stopped) => Err(stopped),
    };
    match pull {
        Ok(pull) => Ok(Exchanged {
            push: answer,
            pull,
            pushed: prepared.push,
            pulled: true,
            pull_stopped: None,
        }),
        Err(stopped) if prepared.push => Ok(Exchanged {
            pull: no_pull(&answer),
            push: answer,
            pushed: true,
            pulled: false,
            pull_stopped: Some(stopped),
        }),
        Err(stopped) => Err(stopped),
    }
}

/// Step 3, under the caller's lock: record rejected pushes as conflicts and
/// apply what was pulled. A row that changed here after the snapshot (the
/// scan picked up an edit while the network call was out) is not
/// overwritten: the pulled version becomes a conflict to settle. An on/off
/// choice is applied when it is newer than the one here.
pub async fn finish(
    registry: &Registry,
    machine_id: &str,
    prepared: &Prepared,
    exchanged: Exchanged,
) -> Result<SyncReport, SkillError> {
    let Exchanged {
        push,
        pull,
        pushed,
        pulled,
        pull_stopped: _,
    } = exchanged;
    // What the relay does with on/off choices, as it said this time. The
    // pull always runs, so it always says.
    let relay_stores_choices = pull.enablement || (pushed && push.enablement);
    let choices_on_relay = if pushed {
        push.enablement
    } else {
        prepared.choices_were_on_relay
    };
    if relay_stores_choices {
        registry.remove_state(RELAY_WITHOUT_ENABLEMENT_KEY).await?;
    } else {
        registry
            .set_state(RELAY_WITHOUT_ENABLEMENT_KEY, "1")
            .await?;
    }
    let resend_choices = relay_stores_choices && !choices_on_relay;
    let accepted = push.accepted.len() as u32;
    let rejected = push.rejected.len() as u32;

    // A rejected local version is still on disk, so record it as the
    // resolvable candidate. The server's conflict row names the version that
    // won; the user can then keep the winner or restore this copy.
    for ack in &push.rejected {
        let Some(conflict) = push
            .conflicts
            .iter()
            .find(|conflict| conflict.skill_id == ack.skill_id)
        else {
            continue;
        };
        let Some(entry) = prepared
            .entries
            .iter()
            .find(|entry| entry.skill_id == ack.skill_id && !entry.deleted)
        else {
            continue;
        };
        let bundle = bundle_for(entry)?;
        registry
            .record_conflict(
                &entry.skill_id,
                &entry.name,
                conflict.local_version.as_deref(),
                &bundle,
                &rein_protocol::SkillSource::Connect {
                    skill_id: entry.skill_id.clone(),
                    version: entry.version.clone(),
                },
                &conflict.reason,
                Utc::now(),
            )
            .await?;
    }

    let mut applied = Vec::new();
    let mut switched = Vec::new();
    let mut choices_synced = Vec::new();
    let mut follow = |skill_id: &str, merged: Merged| {
        if merged.changed && !switched.iter().any(|id| id == skill_id) {
            switched.push(skill_id.to_owned());
        }
        if merged.synced && !choices_synced.iter().any(|id| id == skill_id) {
            choices_synced.push(skill_id.to_owned());
        }
    };
    for entry in &pull.entries {
        // An entry whose content is what this registry held at the
        // snapshot brings only an on/off choice: an edit made here since
        // is not "another version arriving", so it is no conflict.
        let same_content = prepared
            .stamps
            .get(&entry.skill_id)
            .is_some_and(|stamp| stamp.version == entry.version && stamp.deleted == entry.deleted);
        if !same_content
            && apply_entry_since(registry, entry, machine_id, Some(&prepared.revisions)).await?
        {
            applied.push(entry.skill_id.clone());
        }
        if let Some(enablement) = &entry.enabled
            && !entry.deleted
        {
            follow(
                &entry.skill_id,
                apply_enablement(registry, &entry.skill_id, enablement).await?,
            );
        }
    }
    let conflicts = registry.conflicts().await?.len() as u32;
    // A dropped pull leaves the cursor where it was: the push's own
    // cursor would skip what other machines wrote before it.
    let etag = if pulled {
        pull.etag.or(push.etag).or_else(|| prepared.cursor.clone())
    } else {
        prepared.cursor.clone()
    };
    if let Some(etag) = &etag {
        registry.set_state("sync_etag", etag).await?;
    }
    registry
        .set_state("sync_last", &Utc::now().to_rfc3339())
        .await?;

    let (state, message, hint) = if prepared.blocked.is_empty() {
        let message = (rejected > 0)
            .then(|| format!("{accepted} pushed, {rejected} rejected as stale or conflicting"));
        (SkillSyncState::Synced, message, None)
    } else {
        // Everything else synced; the status names what stayed here.
        let names: Vec<&str> = prepared
            .blocked
            .iter()
            .map(|blocked| blocked.name.as_str())
            .collect();
        (
            SkillSyncState::Blocked,
            Some(names.join(", ")),
            prepared.blocked[0].hint.clone(),
        )
    };
    Ok(SyncReport {
        status: SkillSyncStatus {
            state,
            last_sync: Some(Utc::now()),
            pushed: accepted,
            // A skill whose content and choice both arrived counts once.
            pulled: applied
                .iter()
                .chain(switched.iter().filter(|id| !applied.contains(id)))
                .count() as u32,
            conflicts,
            etag,
            message,
            hint,
            blocked: prepared
                .blocked
                .iter()
                .map(|blocked| rein_protocol::SkillSyncBlocked {
                    name: blocked.name.clone(),
                    hint: blocked.hint.clone(),
                })
                .collect(),
        },
        applied,
        switched,
        choices_synced,
        choices_on_relay,
        resend_choices,
    })
}

/// Runs one push/pull cycle in one go (no lock to give back between the
/// steps), as the session signed in now. With `push` false only the pull
/// runs.
pub async fn sync_now(
    registry: &Registry,
    api: &dyn SkillSyncApi,
    machine_id: &str,
    cursor: Option<String>,
    push: bool,
) -> Result<SyncReport, SkillError> {
    let prepared = prepare(
        registry,
        machine_id,
        cursor,
        if push { Push::Always } else { Push::Never },
    )
    .await?;
    let session = api
        .session()
        .ok_or_else(|| SkillError::Sync("not signed in to rein-connect".to_owned()))?;
    let exchanged = exchange(api, &session, &prepared, None, &|| true).await?;
    finish(registry, machine_id, &prepared, exchanged).await
}

/// What merging a pulled on/off choice did ([`apply_enablement`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The choice here changed: the skill is placed again.
    pub changed: bool,
    /// The choice here is now exactly the relay's: nothing of it is left to
    /// push.
    pub synced: bool,
}

/// Merges another machine's on/off choice into this one, harness by harness
/// ([`SkillEnablement::merge`]): for each harness the latest choice wins,
/// and a tie goes to the relay's, the way content does, so every machine
/// ends up with the relay's choice. A harness switched here more recently
/// than the relay knows stays, and goes out with the next push.
pub async fn apply_enablement(
    registry: &Registry,
    skill_id: &str,
    remote: &SkillEnablement,
) -> Result<Merged, SkillError> {
    if registry.get(skill_id).await.is_err() {
        return Ok(Merged::default());
    }
    let mut merged = registry.enablement(skill_id).await?.unwrap_or_default();
    let changed = merged.merge(remote);
    if changed {
        registry.set_enablement(skill_id, &merged).await?;
    }
    Ok(Merged {
        changed,
        synced: merged == *remote,
    })
}

/// Applies one pulled entry. Returns whether the local copy changed.
pub async fn apply_entry(
    registry: &Registry,
    entry: &SkillSyncEntry,
    machine_id: &str,
) -> Result<bool, SkillError> {
    apply_entry_since(registry, entry, machine_id, None).await
}

/// [`apply_entry`], knowing each row's revision when the sync took its
/// snapshot: a row that changed since then changed here, concurrently with
/// the remote version, so the remote version is kept as a conflict rather
/// than written over the local change.
async fn apply_entry_since(
    registry: &Registry,
    entry: &SkillSyncEntry,
    machine_id: &str,
    snapshot: Option<&std::collections::BTreeMap<String, i64>>,
) -> Result<bool, SkillError> {
    let local = registry.get(&entry.skill_id).await.ok();
    let changed_here = match (snapshot, &local) {
        (Some(revisions), Some(record)) => {
            revisions.get(&record.id).copied() != Some(record.revision)
        }
        _ => false,
    };
    let local_vector = local
        .as_ref()
        .map(|record| {
            let mut vector = SkillVersionVector::default();
            vector.clocks.insert(machine_id.to_owned(), record.revision);
            vector
        })
        .unwrap_or_default();

    if let Some(existing) = &local
        && existing.version == entry.version
        && existing.deleted == entry.deleted
    {
        return Ok(false);
    }

    let remote_newer = local
        .as_ref()
        .is_none_or(|existing| entry.updated_at >= existing.updated_at);
    let remote_wins = !changed_here
        && (entry.vector.dominates(&local_vector)
            || (entry.vector.concurrent(&local_vector) && remote_newer));
    if !remote_wins {
        if let Some(existing) = &local {
            let bundle = if entry.deleted {
                None
            } else {
                Some(bundle_for(entry)?)
            };
            if let Some(bundle) = &bundle {
                registry
                    .record_conflict(
                        &existing.id,
                        &existing.name,
                        Some(&existing.version),
                        bundle,
                        &rein_protocol::SkillSource::Connect {
                            skill_id: entry.skill_id.clone(),
                            version: entry.version.clone(),
                        },
                        if changed_here {
                            "this computer changed the skill while another version arrived"
                        } else {
                            "the remote version is older or concurrent"
                        },
                        Utc::now(),
                    )
                    .await?;
            }
        }
        return Ok(false);
    }

    let revision = local.as_ref().map_or(1, |record| record.revision + 1);
    let record = SkillRecord {
        id: entry.skill_id.clone(),
        name: entry.name.clone(),
        description: entry.description.clone(),
        version: entry.version.clone(),
        source: rein_protocol::SkillSource::Connect {
            skill_id: entry.skill_id.clone(),
            version: entry.version.clone(),
        },
        manifest: entry.manifest.clone(),
        revision,
        created_at: local
            .as_ref()
            .map_or(entry.updated_at, |record| record.created_at),
        updated_at: entry.updated_at,
        deleted: entry.deleted,
    };
    let bundle = if entry.deleted {
        None
    } else {
        Some(bundle_for(entry)?)
    };
    registry.upsert_remote(bundle.as_ref(), &record).await?;
    // A tombstone is a change too: the caller must remove managed copies even
    // though there is no bundle to reinstall.
    Ok(true)
}

fn bundle_for(entry: &SkillSyncEntry) -> Result<SkillBundle, SkillError> {
    let bundle = SkillBundle::from_wire(entry.manifest.clone(), entry.files.clone())?;
    if bundle.version() != entry.version {
        return Err(SkillError::Conflict(format!(
            "synced bundle {} does not hash to {}",
            entry.skill_id, entry.version
        )));
    }
    Ok(bundle)
}

/// Folds sync acks into a user-facing message.
pub fn summarise(
    push: &SkillSyncPushResponse,
    pulled: usize,
    conflicts: &[SkillSyncConflict],
) -> String {
    format!(
        "{} accepted, {} rejected, {} applied, {} conflicts",
        push.accepted.len(),
        push.rejected.len(),
        pulled,
        conflicts.len()
    )
}

/// Convenience for tests and diagnostics: the last ack for one skill.
pub fn ack_for<'a>(acks: &'a [SkillSyncAck], skill_id: &str) -> Option<&'a SkillSyncAck> {
    acks.iter().find(|ack| ack.skill_id == skill_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SKILL_FILE, read_bundle};
    use rein_protocol::{SkillManifest, SkillSyncPullResponse, SkillSyncPushResponse};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct FakeApi {
        pushed: Mutex<Vec<SkillSyncEntry>>,
        pull: Mutex<SkillSyncPullResponse>,
    }

    #[async_trait]
    impl SkillSyncApi for FakeApi {
        async fn push(
            &self,
            _session: &str,
            request: SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<SkillSyncPushResponse, SkillError> {
            let mut pushed = self.pushed.lock().unwrap();
            let accepted = request
                .entries
                .iter()
                .map(|entry| SkillSyncAck {
                    skill_id: entry.skill_id.clone(),
                    version: entry.version.clone(),
                    etag: Some("etag-1".into()),
                    accepted: true,
                    reason: None,
                })
                .collect();
            pushed.extend(request.entries);
            Ok(SkillSyncPushResponse {
                enablement: true,
                accepted,
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("etag-1".into()),
                server_time: Utc::now(),
            })
        }

        async fn pull(
            &self,
            _session: &str,
            _request: SkillSyncPull,
        ) -> Result<SkillSyncPullResponse, SkillError> {
            Ok(self.pull.lock().unwrap().clone())
        }
    }

    /// Everything used to go in one request, and past the relay's limit nothing
    /// synced at all, in either direction.
    #[test]
    fn a_large_library_goes_in_several_pushes() {
        let entry = |name: &str, bytes: usize| SkillSyncEntry {
            skill_id: name.into(),
            name: name.into(),
            description: String::new(),
            version: "v".into(),
            manifest: rein_protocol::SkillManifest {
                name: name.into(),
                description: String::new(),
                total_bytes: 0,
                files: Vec::new(),
            },
            files: vec![rein_protocol::SkillBundleFile {
                path: "SKILL.md".into(),
                content: "x".repeat(bytes),
            }],
            vector: SkillVersionVector::default(),
            updated_at: Utc::now(),
            deleted: false,
            expected_etag: None,
            enabled: None,
        };
        let mb = 1024 * 1024;
        let entries: Vec<_> = (0..10)
            .map(|n| entry(&format!("s{n}"), 3 * mb / 2))
            .collect();
        let pushes = batches(&entries);
        assert!(pushes.len() > 1);
        assert!(
            pushes.iter().all(
                |push| push.iter().map(|e| wire_size(&e.files)).sum::<usize>() <= MAX_PUSH_BYTES
            )
        );
        let order: Vec<_> = pushes.iter().flatten().map(|e| e.name.clone()).collect();
        assert_eq!(order, (0..10).map(|n| format!("s{n}")).collect::<Vec<_>>());
        // One larger than a push goes alone, and an empty library is one push.
        let sizes = |entries: &[SkillSyncEntry]| -> Vec<usize> {
            batches(entries).iter().map(Vec::len).collect()
        };
        assert_eq!(
            sizes(&[entry("a", 10), entry("b", 6 * mb), entry("c", 10)]),
            [1, 1, 1]
        );
        assert_eq!(sizes(&[]), [0]);
    }

    async fn registry() -> (tempfile::TempDir, Registry) {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::open(dir.path()).await.unwrap();
        (dir, registry)
    }

    fn skill_bundle(dir: &std::path::Path, name: &str, note: &str) -> SkillBundle {
        let root = dir.join(format!("source-{note}"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: Demo\n---\n\n{note}\n"),
        )
        .unwrap();
        read_bundle(&root).unwrap()
    }

    fn empty_pull() -> SkillSyncPullResponse {
        SkillSyncPullResponse {
            enablement: true,
            entries: Vec::new(),
            conflicts: Vec::new(),
            etag: Some("etag-1".into()),
            server_time: Utc::now(),
            library_sync: None,
        }
    }

    #[tokio::test]
    async fn pushes_local_versions() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let bundle = skill_bundle(source.path(), "demo", "one");
        registry
            .insert(
                &bundle,
                &rein_protocol::SkillSource::LocalFolder { path: "/x".into() },
                Utc::now(),
            )
            .await
            .unwrap();
        let api = FakeApi {
            pushed: Mutex::new(Vec::new()),
            pull: Mutex::new(empty_pull()),
        };
        let report = sync_now(&registry, &api, "machine-a", None, true)
            .await
            .unwrap();
        assert_eq!(report.status.state, SkillSyncState::Synced);
        assert_eq!(report.status.pushed, 1);
        assert_eq!(api.pushed.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_secret_blocks_the_push() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let root = source.path().join("leaky");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(SKILL_FILE),
            "---\nname: leaky\ndescription: Demo\n---\n\nghp_abcdefghijklmnopqrstuvwxyz0123456789\n",
        )
        .unwrap();
        let bundle = read_bundle(&root).unwrap();
        registry
            .insert(
                &bundle,
                &rein_protocol::SkillSource::LocalFolder { path: "/x".into() },
                Utc::now(),
            )
            .await
            .unwrap();
        let api = FakeApi {
            pushed: Mutex::new(Vec::new()),
            pull: Mutex::new(empty_pull()),
        };
        let report = sync_now(&registry, &api, "machine-a", None, true)
            .await
            .unwrap();
        assert_eq!(report.status.state, SkillSyncState::Blocked);
        assert!(report.status.hint.unwrap().contains("SKILL.md"));
        assert!(api.pushed.lock().unwrap().is_empty());
    }

    // ADR-135: one leaky skill stays here; the others still go, and what
    // another machine changed still arrives.
    #[tokio::test]
    async fn a_secret_holds_back_only_its_own_skill() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let root = source.path().join("leaky");
        std::fs::create_dir_all(&root).unwrap();
        // Built at runtime so the repository holds no secret-shaped literal.
        let token = format!("ghp_{}", "a1b2c3d4e5".repeat(4));
        std::fs::write(
            root.join(SKILL_FILE),
            format!("---\nname: leaky\ndescription: Demo\n---\n\n{token}\n"),
        )
        .unwrap();
        let leaky = read_bundle(&root).unwrap();
        let local = rein_protocol::SkillSource::LocalFolder { path: "/x".into() };
        registry.insert(&leaky, &local, Utc::now()).await.unwrap();
        let clean = skill_bundle(source.path(), "clean", "one");
        let clean = registry.insert(&clean, &local, Utc::now()).await.unwrap();

        let remote = skill_bundle(source.path(), "remote", "from b");
        let mut vector = SkillVersionVector::default();
        vector.clocks.insert("machine-b".into(), 1);
        let mut pull = empty_pull();
        pull.entries.push(SkillSyncEntry {
            skill_id: "sk_remote".into(),
            name: "remote".into(),
            description: "Demo".into(),
            version: remote.version(),
            manifest: remote.manifest.clone(),
            files: remote.wire_files(),
            vector,
            updated_at: Utc::now(),
            deleted: false,
            expected_etag: None,
            enabled: None,
        });
        let api = FakeApi {
            pushed: Mutex::new(Vec::new()),
            pull: Mutex::new(pull),
        };
        let report = sync_now(&registry, &api, "machine-a", None, true)
            .await
            .unwrap();
        let pushed: Vec<String> = api
            .pushed
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.skill_id.clone())
            .collect();
        assert_eq!(pushed, vec![clean.id.clone()]);
        assert_eq!(report.applied, vec!["sk_remote".to_owned()]);
        assert_eq!(report.status.state, SkillSyncState::Blocked);
        assert_eq!(report.status.message.as_deref(), Some("leaky"));
        assert!(report.status.hint.unwrap().contains("SKILL.md:6"));
        assert!(report.status.last_sync.is_some());

        // A sync that only pulls still says what stayed here.
        let again = sync_now(&registry, &api, "machine-a", None, false)
            .await
            .unwrap();
        assert_eq!(again.status.state, SkillSyncState::Blocked);
    }

    // ADR-135 round 2: several leaky skills each say what to fix, not
    // only the first one.
    #[tokio::test]
    async fn every_held_back_skill_says_what_to_fix() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let local = rein_protocol::SkillSource::LocalFolder { path: "/x".into() };
        for (name, line) in [("leaky", 0), ("drippy", 2)] {
            let root = source.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            // Built at runtime so the repository holds no secret-shaped literal.
            let token = format!("ghp_{}", "a1b2c3d4e5".repeat(4));
            std::fs::write(
                root.join(SKILL_FILE),
                format!(
                    "---\nname: {name}\ndescription: Demo\n---\n{}\n{token}\n",
                    "\n".repeat(line)
                ),
            )
            .unwrap();
            let bundle = read_bundle(&root).unwrap();
            registry.insert(&bundle, &local, Utc::now()).await.unwrap();
        }
        let api = FakeApi {
            pushed: Mutex::new(Vec::new()),
            pull: Mutex::new(empty_pull()),
        };
        let report = sync_now(&registry, &api, "machine-a", None, true)
            .await
            .unwrap();
        assert_eq!(report.status.state, SkillSyncState::Blocked);
        let blocked = &report.status.blocked;
        assert_eq!(blocked.len(), 2, "{blocked:?}");
        let hint = |name: &str| {
            blocked
                .iter()
                .find(|blocked| blocked.name == name)
                .and_then(|blocked| blocked.hint.clone())
                .unwrap_or_default()
        };
        assert!(hint("leaky").contains("SKILL.md:6"), "{}", hint("leaky"));
        assert!(hint("drippy").contains("SKILL.md:8"), "{}", hint("drippy"));
    }

    // ADR-135 round 2: a skill whose content and on/off choice arrive in
    // one entry is one skill pulled.
    #[tokio::test]
    async fn content_and_choice_together_count_as_one_pulled_skill() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let local = rein_protocol::SkillSource::LocalFolder { path: "/x".into() };
        let one = skill_bundle(source.path(), "demo", "one");
        let record = registry.insert(&one, &local, Utc::now()).await.unwrap();
        let two = skill_bundle(source.path(), "demo", "two");
        let mut vector = SkillVersionVector::default();
        vector.clocks.insert("machine-b".into(), 9);
        let mut pull = empty_pull();
        pull.entries.push(SkillSyncEntry {
            skill_id: record.id.clone(),
            name: "demo".into(),
            description: two.manifest.description.clone(),
            version: two.version(),
            manifest: two.manifest.clone(),
            files: two.wire_files(),
            vector,
            updated_at: Utc::now() + chrono::Duration::hours(1),
            deleted: false,
            expected_etag: None,
            enabled: Some(choices(&[("codex", false, Utc::now())])),
        });
        let api = FakeApi {
            pushed: Mutex::new(Vec::new()),
            pull: Mutex::new(pull),
        };
        let report = sync_now(&registry, &api, "machine-a", None, false)
            .await
            .unwrap();
        assert_eq!(report.applied, vec![record.id.clone()]);
        assert_eq!(report.switched, vec![record.id.clone()]);
        assert_eq!(report.status.pulled, 1);
    }

    /// An on/off choice of these harnesses.
    fn choices(harnesses: &[(&str, bool, chrono::DateTime<Utc>)]) -> SkillEnablement {
        SkillEnablement {
            harnesses: harnesses
                .iter()
                .map(|(slug, on, updated_at)| {
                    (
                        (*slug).to_owned(),
                        rein_protocol::SkillHarnessChoice {
                            on: *on,
                            updated_at: *updated_at,
                        },
                    )
                })
                .collect(),
        }
    }

    // ADR-135: for each harness the latest on/off choice wins, whichever
    // machine made it; a harness switched here more recently stays.
    #[tokio::test]
    async fn the_latest_on_off_choice_wins_harness_by_harness() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let bundle = skill_bundle(source.path(), "demo", "one");
        let local = rein_protocol::SkillSource::LocalFolder { path: "/x".into() };
        let record = registry.insert(&bundle, &local, Utc::now()).await.unwrap();
        let now = Utc::now();
        let earlier = now - chrono::Duration::seconds(5);
        let later = now + chrono::Duration::seconds(5);
        registry
            .set_enablement(&record.id, &choices(&[("codex", true, now)]))
            .await
            .unwrap();
        let older = choices(&[("codex", false, earlier)]);
        assert_eq!(
            apply_enablement(&registry, &record.id, &older)
                .await
                .unwrap(),
            Merged {
                changed: false,
                synced: false
            }
        );
        let newer = choices(&[("codex", false, later)]);
        assert_eq!(
            apply_enablement(&registry, &record.id, &newer)
                .await
                .unwrap(),
            Merged {
                changed: true,
                synced: true
            }
        );
        assert_eq!(registry.enablement(&record.id).await.unwrap(), Some(newer));

        // Claude Code switched here later than the relay knows: it stays,
        // the relay's Codex choice comes in, and the merge is not yet the
        // relay's (Claude Code still has to go out).
        registry
            .set_enablement(
                &record.id,
                &choices(&[("codex", false, later), ("claude-code", false, later)]),
            )
            .await
            .unwrap();
        let relay = choices(&[("codex", true, later + chrono::Duration::seconds(1))]);
        assert_eq!(
            apply_enablement(&registry, &record.id, &relay)
                .await
                .unwrap(),
            Merged {
                changed: true,
                synced: false
            }
        );
        let merged = registry.enablement(&record.id).await.unwrap().unwrap();
        assert_eq!(merged.on_for("codex"), Some(true));
        assert_eq!(merged.on_for("claude-code"), Some(false));

        // A skill this registry does not have is not given a choice.
        assert_eq!(
            apply_enablement(&registry, "sk_missing", &choices(&[("codex", true, now)]))
                .await
                .unwrap(),
            Merged::default()
        );
    }

    // DeepSeek round 3: a tie on one harness goes to the relay's choice, as
    // content does, so two machines that switched at the same microsecond
    // end up the same instead of each keeping its own.
    #[tokio::test]
    async fn a_tie_goes_to_the_relay_choice() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let bundle = skill_bundle(source.path(), "demo", "one");
        let local = rein_protocol::SkillSource::LocalFolder { path: "/x".into() };
        let record = registry.insert(&bundle, &local, Utc::now()).await.unwrap();
        let at = Utc::now();
        registry
            .set_enablement(&record.id, &choices(&[("codex", true, at)]))
            .await
            .unwrap();
        let relay = choices(&[("codex", false, at)]);
        assert_eq!(
            apply_enablement(&registry, &record.id, &relay)
                .await
                .unwrap(),
            Merged {
                changed: true,
                synced: true
            }
        );
        assert_eq!(registry.enablement(&record.id).await.unwrap(), Some(relay));
    }

    #[tokio::test]
    async fn applies_a_remote_entry_and_rejects_a_stale_one() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let bundle = skill_bundle(source.path(), "demo", "remote");
        let mut vector = SkillVersionVector::default();
        vector.clocks.insert("machine-b".into(), 4);
        let entry = SkillSyncEntry {
            skill_id: "sk_remote".into(),
            name: "demo".into(),
            description: "Demo".into(),
            version: bundle.version(),
            manifest: bundle.manifest.clone(),
            files: bundle.wire_files(),
            vector: vector.clone(),
            updated_at: Utc::now(),
            deleted: false,
            expected_etag: None,
            enabled: None,
        };
        assert!(apply_entry(&registry, &entry, "machine-a").await.unwrap());
        assert_eq!(registry.list().await.unwrap()[0].id, "sk_remote");

        let mut stale = entry.clone();
        let stale_bundle = skill_bundle(source.path(), "demo", "stale");
        stale.version = stale_bundle.version();
        stale.manifest = stale_bundle.manifest.clone();
        stale.files = stale_bundle.wire_files();
        stale.updated_at = Utc::now() - chrono::Duration::hours(1);
        let mut stale_vector = SkillVersionVector::default();
        stale_vector.clocks.insert("machine-b".into(), 3);
        stale.vector = stale_vector;
        assert!(!apply_entry(&registry, &stale, "machine-a").await.unwrap());
        assert_eq!(registry.conflicts().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn applying_a_tombstone_hides_the_skill() {
        let (_dir, registry) = registry().await;
        let source = tempfile::tempdir().unwrap();
        let bundle = skill_bundle(source.path(), "demo", "one");
        let record = registry
            .insert(
                &bundle,
                &rein_protocol::SkillSource::LocalFolder { path: "/x".into() },
                Utc::now(),
            )
            .await
            .unwrap();
        let mut vector = SkillVersionVector::default();
        vector.clocks.insert("machine-b".into(), 2);
        let entry = SkillSyncEntry {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            description: record.description.clone(),
            version: record.version.clone(),
            manifest: record.manifest.clone(),
            files: Vec::new(),
            vector,
            updated_at: Utc::now() + chrono::Duration::seconds(1),
            deleted: true,
            expected_etag: None,
            enabled: None,
        };
        assert!(apply_entry(&registry, &entry, "machine-a").await.unwrap());
        assert!(matches!(
            registry.get(&record.id).await,
            Err(SkillError::NotFound(_))
        ));
    }

    #[test]
    fn manifest_round_trips_through_wire_files() {
        let manifest = SkillManifest {
            name: "demo".into(),
            description: "Demo".into(),
            total_bytes: 1,
            files: vec![rein_protocol::SkillFile {
                path: "SKILL.md".into(),
                size: 1,
                blake3: blake3::hash(b"x").to_hex().to_string(),
                executable: false,
            }],
        };
        let files = vec![rein_protocol::SkillBundleFile {
            path: "SKILL.md".into(),
            content: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD_NO_PAD,
                b"x",
            ),
        }];
        let bundle = SkillBundle::from_wire(manifest, files).unwrap();
        assert_eq!(bundle.files.len(), 1);
        assert_eq!(bundle.wire_files().len(), 1);
    }

    #[test]
    fn an_empty_pull_has_a_cursor() {
        let pull = empty_pull();
        assert_eq!(pull.etag.as_deref(), Some("etag-1"));
        assert!(pull.entries.is_empty());
        let _: BTreeMap<String, i64> = BTreeMap::new();
    }
}
