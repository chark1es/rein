//! The plaintext of vault records (ADR-249, DESIGN §3.4 and §4.3).
//!
//! Whatever the local columns are, a memory note travels as exactly the
//! frozen record v1 below, as canonical JSON (fields in this order, tags
//! sorted and unique). A new field needs a version bump and a merge rule in
//! the same change; the golden test pins the bytes.
//!
//! A delete is the same record id with `deleted: true` on the wire and a
//! small payload: the id, the content hash, the scope and who deleted it,
//! never the note.
//!
//! The encoders **refuse** what never syncs: a note that is local only, a
//! legacy thread note, a scope other than global or a `git:` project, a
//! proposal (this computer's review item), a `path:` project and its
//! layer, and a layer kept on this computer only.

use serde::{Deserialize, Serialize};

/// The memory record's payload version.
pub const MEMORY_RECORD_VERSION: u32 = 1;
/// The project record's payload version.
pub const PROJECT_RECORD_VERSION: u32 = 1;
/// The prompt record's payload version.
pub const PROMPT_RECORD_VERSION: u32 = 1;

/// Why a row is never sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The note or layer is kept on this computer only.
    #[error("kept on this computer only")]
    LocalOnly,
    /// A legacy thread note (no kind).
    #[error("a legacy thread note")]
    LegacyThread,
    /// A scope other than global or a `git:` project.
    #[error("a scope that never syncs")]
    Scope,
    /// A `path:` project, or a layer of one.
    #[error("a folder project kept on this computer")]
    PathProject,
    /// A suggested change or delete: this computer's review item.
    #[error("a proposal waiting for review here")]
    Proposal,
}

/// Who stands behind a synced note (derived from the local origin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordOrigin {
    /// The person.
    Person,
    /// An agent rein ran.
    Agent,
    /// An outside agent.
    Outside,
}

/// Where a synced note came from. No thread id: a thread id means nothing on
/// another computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSource {
    /// The harness that wrote it.
    pub harness: Option<String>,
    /// The model that wrote it.
    pub model: Option<String>,
    /// The computer it was first written on.
    pub device: Option<String>,
}

/// The frozen memory record, v1. Field order is the canonical order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecord {
    /// Always [`MEMORY_RECORD_VERSION`].
    pub v: u32,
    /// `mem_<uuid7>`.
    pub id: String,
    /// `global` or `project`.
    pub scope: String,
    /// The `git:` project, for a project note.
    pub project_id: Option<String>,
    /// preference | convention | fact | lesson.
    pub kind: String,
    /// The title.
    pub title: String,
    /// The body.
    pub body: String,
    /// Sorted, unique.
    pub tags: Vec<String>,
    /// active | suggested | archived | superseded.
    pub status: String,
    /// Pinned by the person.
    pub pinned: bool,
    /// Who stands behind it.
    pub origin: RecordOrigin,
    /// A person accepted or edited it.
    pub accepted: bool,
    /// The note that replaced it.
    pub superseded_by: Option<String>,
    /// The other side of its conflict pair.
    pub conflicts_with: Option<String>,
    /// When it stopped holding.
    pub valid_to: Option<String>,
    /// Where it came from.
    pub source: RecordSource,
    /// RFC 3339, as the writing computer stored it.
    pub created_at: String,
    /// RFC 3339, as the writing computer stored it; never the apply time.
    pub updated_at: String,
    /// Day granularity, max-merged.
    pub last_used_at: Option<String>,
    /// The normalised hash of title and body.
    pub content_hash: String,
}

/// Who deleted a note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletedBy {
    /// The person.
    Person,
    /// rein's retention.
    Retention,
}

/// A deleted note's payload: the synced tombstone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDeleted {
    /// Always [`MEMORY_RECORD_VERSION`].
    pub v: u32,
    /// The note's id (the receiver finds its row by it).
    pub id: String,
    /// The hash a re-create is refused by.
    pub content_hash: String,
    /// `global` or `project`.
    pub scope: String,
    /// The `git:` project, for a project note.
    pub project_id: Option<String>,
    /// Who deleted it.
    pub deleted_by: DeletedBy,
}

/// A project identity record (ADR-247).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    /// Always [`PROJECT_RECORD_VERSION`].
    pub v: u32,
    /// `git:<root>` or `git:<root>#<remote>`.
    pub project_id: String,
    /// The repository name.
    pub display_name: String,
    /// Normalised remotes, first seen first.
    pub remotes: Vec<String>,
    /// Every root commit, sorted.
    pub roots: Vec<String>,
    /// The read-through alias target.
    pub merged_into: Option<String>,
    /// A fork kept apart.
    pub split_by_remote: bool,
    /// The duplicate winner's first key.
    pub created_at: String,
    /// The last edit, as sent.
    pub updated_at: String,
}

/// An instruction layer (ADR-242).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptRecord {
    /// Always [`PROMPT_RECORD_VERSION`].
    pub v: u32,
    /// `global` or `project:<git:…>`.
    pub layer: String,
    /// The text.
    pub body: String,
    /// Project layers: keep the all-projects layer.
    pub inherit_global: bool,
    /// The last save, as sent.
    pub updated_at: String,
}

/// A deleted layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptDeleted {
    /// Always [`PROMPT_RECORD_VERSION`].
    pub v: u32,
    /// `global` or `project:<git:…>`.
    pub layer: String,
    /// Who deleted it.
    pub deleted_by: DeletedBy,
}

/// A local note as the encoder reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalNote {
    /// Its id.
    pub id: String,
    /// `kind` column; `None` for a legacy thread note.
    pub kind: Option<String>,
    /// `scope_kind`.
    pub scope_kind: String,
    /// `scope_id`.
    pub scope_id: String,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// Tags as stored.
    pub tags: Vec<String>,
    /// Status.
    pub status: String,
    /// Pinned.
    pub pinned: bool,
    /// The P1 origin column.
    pub origin: String,
    /// Accepted.
    pub accepted: bool,
    /// Local only.
    pub local_only: bool,
    /// A proposal row (`proposal_json IS NOT NULL`).
    pub proposal: bool,
    /// Superseded by.
    pub superseded_by: Option<String>,
    /// Conflicts with.
    pub conflicts_with: Option<String>,
    /// Valid to.
    pub valid_to: Option<String>,
    /// Source harness.
    pub source_harness: Option<String>,
    /// Source thread (only to tell an agent from an outside agent).
    pub has_thread: bool,
    /// Origin model.
    pub origin_model: Option<String>,
    /// Origin device.
    pub origin_device: Option<String>,
    /// Created at.
    pub created_at: String,
    /// Updated at.
    pub updated_at: String,
    /// Last used at.
    pub last_used_at: Option<String>,
    /// Content hash.
    pub content_hash: String,
}

/// Whether a project id is one that syncs (`git:`).
pub fn syncable_project(project_id: &str) -> bool {
    project_id.starts_with("git:")
}

/// The record id's logical part of a layer row (`prompt:global`,
/// `prompt:project:<pid>`, DESIGN §4.3).
pub fn prompt_logical_id(layer_id: &str) -> String {
    format!("prompt:{layer_id}")
}

/// The origin a P1 origin column syncs as.
pub fn record_origin(origin: &str, harness: Option<&str>, has_thread: bool) -> RecordOrigin {
    match origin {
        "user_authored" | "user_requested" => RecordOrigin::Person,
        _ if harness.is_none() && !has_thread => RecordOrigin::Outside,
        _ => RecordOrigin::Agent,
    }
}

/// The P1 origin column a synced origin is stored as.
pub fn local_origin(origin: RecordOrigin) -> &'static str {
    match origin {
        RecordOrigin::Person => "user_authored",
        RecordOrigin::Agent | RecordOrigin::Outside => "agent_proposed",
    }
}

fn sorted_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = tags.to_vec();
    out.sort();
    out.dedup();
    out
}

/// Checks a note may sync at all.
pub fn note_syncs(note: &LocalNote) -> Result<(), Refusal> {
    if note.local_only {
        return Err(Refusal::LocalOnly);
    }
    if note.proposal {
        return Err(Refusal::Proposal);
    }
    match note.scope_kind.as_str() {
        "global" => {}
        "project" if syncable_project(&note.scope_id) => {}
        "project" => return Err(Refusal::PathProject),
        _ => return Err(Refusal::Scope),
    }
    if note.kind.is_none() {
        return Err(Refusal::LegacyThread);
    }
    Ok(())
}

/// The frozen record of a local note, or why it never syncs.
pub fn memory_record(note: &LocalNote) -> Result<MemoryRecord, Refusal> {
    note_syncs(note)?;
    let project = note.scope_kind == "project";
    Ok(MemoryRecord {
        v: MEMORY_RECORD_VERSION,
        id: note.id.clone(),
        scope: note.scope_kind.clone(),
        project_id: project.then(|| note.scope_id.clone()),
        kind: note.kind.clone().unwrap_or_default(),
        title: note.title.clone(),
        body: note.body.clone(),
        tags: sorted_tags(&note.tags),
        status: note.status.clone(),
        pinned: note.pinned,
        origin: record_origin(
            &note.origin,
            note.source_harness.as_deref(),
            note.has_thread,
        ),
        accepted: note.accepted,
        superseded_by: note.superseded_by.clone(),
        conflicts_with: note.conflicts_with.clone(),
        valid_to: note.valid_to.clone(),
        source: RecordSource {
            harness: note.source_harness.clone(),
            model: note.origin_model.clone(),
            device: note.origin_device.clone(),
        },
        created_at: note.created_at.clone(),
        updated_at: note.updated_at.clone(),
        last_used_at: note.last_used_at.clone(),
        content_hash: note.content_hash.clone(),
    })
}

/// The delete payload of a note, or why it never syncs.
pub fn memory_deleted(
    id: &str,
    content_hash: &str,
    scope_kind: &str,
    scope_id: &str,
    deleted_by: DeletedBy,
) -> Result<MemoryDeleted, Refusal> {
    match scope_kind {
        "global" => {}
        "project" if syncable_project(scope_id) => {}
        "project" => return Err(Refusal::PathProject),
        _ => return Err(Refusal::Scope),
    }
    Ok(MemoryDeleted {
        v: MEMORY_RECORD_VERSION,
        id: id.to_owned(),
        content_hash: content_hash.to_owned(),
        scope: scope_kind.to_owned(),
        project_id: (scope_kind == "project").then(|| scope_id.to_owned()),
        deleted_by,
    })
}

/// Who a tombstone's actor label names (`you` is the person; anything else
/// is rein, retention).
pub fn deleted_by_of(actor_label: &str) -> DeletedBy {
    if actor_label == "you" {
        DeletedBy::Person
    } else {
        DeletedBy::Retention
    }
}

/// The record of a project, or why it never syncs.
#[allow(clippy::too_many_arguments)]
pub fn project_record(
    project_id: &str,
    display_name: &str,
    remotes: &[String],
    roots: &[String],
    merged_into: Option<&str>,
    split_by_remote: bool,
    created_at: &str,
    updated_at: &str,
) -> Result<ProjectRecord, Refusal> {
    if !syncable_project(project_id) {
        return Err(Refusal::PathProject);
    }
    Ok(ProjectRecord {
        v: PROJECT_RECORD_VERSION,
        project_id: project_id.to_owned(),
        display_name: display_name.to_owned(),
        remotes: remotes.to_vec(),
        roots: sorted_tags(roots),
        // An alias of a folder project is never named on the wire.
        merged_into: merged_into
            .filter(|target| syncable_project(target))
            .map(str::to_owned),
        split_by_remote,
        created_at: created_at.to_owned(),
        updated_at: updated_at.to_owned(),
    })
}

/// Whether a layer may sync.
pub fn layer_syncs(layer_id: &str, local_only: bool) -> Result<(), Refusal> {
    if local_only {
        return Err(Refusal::LocalOnly);
    }
    match layer_id.strip_prefix("project:") {
        None if layer_id == "global" => Ok(()),
        Some(project) if syncable_project(project) => Ok(()),
        Some(_) => Err(Refusal::PathProject),
        None => Err(Refusal::Scope),
    }
}

/// The record of a layer, or why it never syncs.
pub fn prompt_record(
    layer_id: &str,
    body: &str,
    inherit_global: bool,
    local_only: bool,
    updated_at: &str,
) -> Result<PromptRecord, Refusal> {
    layer_syncs(layer_id, local_only)?;
    Ok(PromptRecord {
        v: PROMPT_RECORD_VERSION,
        layer: layer_id.to_owned(),
        body: body.to_owned(),
        inherit_global: inherit_global || layer_id == "global",
        updated_at: updated_at.to_owned(),
    })
}

/// Canonical JSON bytes of a record.
pub fn canonical<T: Serialize>(record: &T) -> Vec<u8> {
    serde_json::to_vec(record).unwrap_or_default()
}

/// Why a pulled payload could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// Not JSON of the expected shape.
    #[error("the record could not be read: {0}")]
    Shape(String),
    /// A payload version this build does not know.
    #[error("a record version this rein does not know ({0})")]
    Version(u32),
    /// A field broke the never-sync rules (another build sealed it).
    #[error("a record that never syncs: {0}")]
    Refused(Refusal),
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, DecodeError> {
    serde_json::from_slice(bytes).map_err(|error| DecodeError::Shape(error.to_string()))
}

/// Reads a pulled live memory record, refusing what never syncs.
pub fn decode_memory(bytes: &[u8]) -> Result<MemoryRecord, DecodeError> {
    let record: MemoryRecord = decode(bytes)?;
    if record.v != MEMORY_RECORD_VERSION {
        return Err(DecodeError::Version(record.v));
    }
    match (record.scope.as_str(), record.project_id.as_deref()) {
        ("global", None) => {}
        ("project", Some(project)) if syncable_project(project) => {}
        _ => return Err(DecodeError::Refused(Refusal::Scope)),
    }
    if rein_protocol::MemoryKind::parse(&record.kind).is_none() {
        return Err(DecodeError::Shape("unknown kind".into()));
    }
    if rein_protocol::MemoryStatus::parse(&record.status).is_none() {
        return Err(DecodeError::Shape("unknown status".into()));
    }
    Ok(record)
}

/// Reads a pulled memory delete.
pub fn decode_memory_deleted(bytes: &[u8]) -> Result<MemoryDeleted, DecodeError> {
    let record: MemoryDeleted = decode(bytes)?;
    if record.v != MEMORY_RECORD_VERSION {
        return Err(DecodeError::Version(record.v));
    }
    Ok(record)
}

/// Reads a pulled project record.
pub fn decode_project(bytes: &[u8]) -> Result<ProjectRecord, DecodeError> {
    let record: ProjectRecord = decode(bytes)?;
    if record.v != PROJECT_RECORD_VERSION {
        return Err(DecodeError::Version(record.v));
    }
    if crate::project::key_root(&record.project_id).is_none() {
        return Err(DecodeError::Refused(Refusal::PathProject));
    }
    Ok(record)
}

/// Reads a pulled layer.
pub fn decode_prompt(bytes: &[u8]) -> Result<PromptRecord, DecodeError> {
    let record: PromptRecord = decode(bytes)?;
    if record.v != PROMPT_RECORD_VERSION {
        return Err(DecodeError::Version(record.v));
    }
    layer_syncs(&record.layer, false).map_err(DecodeError::Refused)?;
    Ok(record)
}

/// Reads a pulled layer delete.
pub fn decode_prompt_deleted(bytes: &[u8]) -> Result<PromptDeleted, DecodeError> {
    let record: PromptDeleted = decode(bytes)?;
    if record.v != PROMPT_RECORD_VERSION {
        return Err(DecodeError::Version(record.v));
    }
    layer_syncs(&record.layer, false).map_err(DecodeError::Refused)?;
    Ok(record)
}

// The secret check reads every field a person, a repository or an agent
// can put text into, ids included: a fork's project id carries its remote,
// so a live value in a repository name would ride out in every note,
// layer id and alias of that fork (final council C P0-5). Push and pull use
// these same lists, for live records and deletes alike.

/// The texts of a memory record the secret check reads.
pub fn memory_texts(record: &MemoryRecord) -> Vec<&str> {
    let mut out = vec![record.title.as_str(), record.body.as_str()];
    out.extend(record.tags.iter().map(String::as_str));
    out.extend(
        [
            record.project_id.as_deref(),
            record.superseded_by.as_deref(),
            record.conflicts_with.as_deref(),
            record.source.harness.as_deref(),
            record.source.model.as_deref(),
            record.source.device.as_deref(),
        ]
        .into_iter()
        .flatten(),
    );
    out
}

/// The texts of a memory delete the secret check reads.
pub fn memory_deleted_texts(record: &MemoryDeleted) -> Vec<&str> {
    let mut out = vec![record.id.as_str()];
    out.extend(record.project_id.as_deref());
    out
}

/// The texts of a project record the secret check reads.
pub fn project_texts(record: &ProjectRecord) -> Vec<&str> {
    let mut out = vec![record.project_id.as_str(), record.display_name.as_str()];
    out.extend(record.remotes.iter().map(String::as_str));
    out.extend(record.roots.iter().map(String::as_str));
    out.extend(record.merged_into.as_deref());
    out
}

/// The texts of a layer the secret check reads.
pub fn prompt_texts(record: &PromptRecord) -> Vec<&str> {
    vec![record.layer.as_str(), record.body.as_str()]
}

/// The texts of a layer delete the secret check reads.
pub fn prompt_deleted_texts(record: &PromptDeleted) -> Vec<&str> {
    vec![record.layer.as_str()]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn note() -> LocalNote {
        LocalNote {
            id: "mem_0190a0b0-0000-7000-8000-000000000001".into(),
            kind: Some("convention".into()),
            scope_kind: "project".into(),
            scope_id: format!("git:{}", "a".repeat(40)),
            title: "Run tests with nextest".into(),
            body: "Use cargo nextest run -p rein-memory.".into(),
            tags: vec!["testing".into(), "cargo".into(), "testing".into()],
            status: "active".into(),
            pinned: false,
            origin: "agent_proposed".into(),
            accepted: false,
            local_only: false,
            proposal: false,
            superseded_by: None,
            conflicts_with: None,
            valid_to: None,
            source_harness: Some("codex".into()),
            has_thread: true,
            origin_model: Some("gpt".into()),
            origin_device: Some("desk".into()),
            created_at: "2026-12-01T10:00:00.000000Z".into(),
            updated_at: "2026-12-02T10:00:00.000000Z".into(),
            last_used_at: Some("2026-12-03T00:00:00.000000Z".into()),
            content_hash: "0123456789abcdef0123456789abcdef".into(),
        }
    }

    /// The frozen record v1, byte for byte. Changing it needs a version bump
    /// and a merge rule (DESIGN DL-35).
    #[test]
    fn the_memory_record_is_frozen() {
        let record = memory_record(&note()).unwrap();
        let json = String::from_utf8(canonical(&record)).unwrap();
        let root = "a".repeat(40);
        let expected = format!(
            "{{\"v\":1,\"id\":\"mem_0190a0b0-0000-7000-8000-000000000001\",\"scope\":\"project\",\
             \"project_id\":\"git:{root}\",\"kind\":\"convention\",\"title\":\"Run tests with nextest\",\
             \"body\":\"Use cargo nextest run -p rein-memory.\",\"tags\":[\"cargo\",\"testing\"],\
             \"status\":\"active\",\"pinned\":false,\"origin\":\"agent\",\"accepted\":false,\
             \"superseded_by\":null,\"conflicts_with\":null,\"valid_to\":null,\
             \"source\":{{\"harness\":\"codex\",\"model\":\"gpt\",\"device\":\"desk\"}},\
             \"created_at\":\"2026-12-01T10:00:00.000000Z\",\"updated_at\":\"2026-12-02T10:00:00.000000Z\",\
             \"last_used_at\":\"2026-12-03T00:00:00.000000Z\",\"content_hash\":\"0123456789abcdef0123456789abcdef\"}}"
        );
        assert_eq!(json, expected);
        assert_eq!(decode_memory(json.as_bytes()).unwrap(), record);
    }

    #[test]
    fn the_delete_payload_carries_no_note() {
        let deleted = memory_deleted(
            "mem_x",
            "0123456789abcdef0123456789abcdef",
            "global",
            "global",
            DeletedBy::Person,
        )
        .unwrap();
        let json = String::from_utf8(canonical(&deleted)).unwrap();
        assert_eq!(
            json,
            "{\"v\":1,\"id\":\"mem_x\",\"content_hash\":\"0123456789abcdef0123456789abcdef\",\
             \"scope\":\"global\",\"project_id\":null,\"deleted_by\":\"person\"}"
        );
        assert_eq!(decode_memory_deleted(json.as_bytes()).unwrap(), deleted);
    }

    #[test]
    fn every_never_sync_class_is_refused() {
        let mut local = note();
        local.local_only = true;
        assert_eq!(memory_record(&local), Err(Refusal::LocalOnly));

        let mut legacy = note();
        legacy.kind = None;
        legacy.scope_kind = "thread".into();
        assert_eq!(memory_record(&legacy), Err(Refusal::Scope));
        legacy.scope_kind = "global".into();
        legacy.scope_id = "global".into();
        assert_eq!(memory_record(&legacy), Err(Refusal::LegacyThread));

        let mut machine = note();
        machine.scope_kind = "machine".into();
        assert_eq!(memory_record(&machine), Err(Refusal::Scope));

        let mut folder = note();
        folder.scope_id = "path:abc".into();
        assert_eq!(memory_record(&folder), Err(Refusal::PathProject));

        let mut proposal = note();
        proposal.proposal = true;
        assert_eq!(memory_record(&proposal), Err(Refusal::Proposal));

        assert_eq!(
            memory_deleted("m", "h", "project", "path:abc", DeletedBy::Person),
            Err(Refusal::PathProject)
        );
        assert_eq!(
            project_record("path:abc", "x", &[], &[], None, false, "t", "t"),
            Err(Refusal::PathProject)
        );
        assert_eq!(
            prompt_record("project:path:abc", "b", true, false, "t"),
            Err(Refusal::PathProject)
        );
        assert_eq!(
            prompt_record("global", "b", true, true, "t"),
            Err(Refusal::LocalOnly)
        );
        assert!(
            prompt_record("global", "b", false, false, "t")
                .unwrap()
                .inherit_global
        );
    }

    #[test]
    fn a_pulled_record_in_a_scope_that_never_syncs_is_not_read() {
        let mut record = memory_record(&note()).unwrap();
        record.project_id = Some("path:abc".into());
        let bytes = canonical(&record);
        assert!(matches!(
            decode_memory(&bytes),
            Err(DecodeError::Refused(Refusal::Scope))
        ));
        let mut record = memory_record(&note()).unwrap();
        record.v = 2;
        assert_eq!(
            decode_memory(&canonical(&record)),
            Err(DecodeError::Version(2))
        );
    }

    #[test]
    fn origins_round_trip_through_the_record() {
        assert_eq!(
            record_origin("user_authored", None, false),
            RecordOrigin::Person
        );
        assert_eq!(
            record_origin("agent_proposed", None, false),
            RecordOrigin::Outside
        );
        assert_eq!(
            record_origin("agent_proposed", Some("codex"), true),
            RecordOrigin::Agent
        );
        assert_eq!(local_origin(RecordOrigin::Person), "user_authored");
    }
}
