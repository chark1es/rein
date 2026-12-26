//! The files CI made for a pull request: which ones a commit has, what is in
//! one, and its pages.
//!
//! An artifact is whatever a workflow uploaded, so everything here except the
//! ids was written by the pull request's author. The daemon downloads and
//! unpacks it in memory within fixed bounds; a client shows a page only in a
//! sandboxed frame without network access.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::forge::ForgeRepoRef;

/// One artifact of one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeArtifact {
    /// The daemon's id for it, to send back as it is.
    pub artifact_id: String,
    /// Its name: the upload's on GitHub, the job's on GitLab.
    pub name: String,
    /// The workflow or pipeline it came from, when the forge names it.
    pub source: Option<String>,
    /// Where the forge shows that run.
    pub web_url: Option<String>,
    /// Size of the archive, when the forge reports it.
    #[ts(type = "number | null")]
    pub size_bytes: Option<u64>,
    /// When it was uploaded.
    pub created_at: Option<DateTime<Utc>>,
    /// When the forge deletes it.
    pub expires_at: Option<DateTime<Utc>>,
    /// The forge no longer has the files.
    pub expired: bool,
}

/// The artifacts of one commit of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeArtifacts {
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The commit they were made from.
    pub revision: String,
    /// The artifacts, newest run first.
    pub artifacts: Vec<ForgeArtifact>,
    /// There are more runs or artifacts than were read.
    pub truncated: bool,
}

/// One file in an artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeArtifactEntry {
    /// Path in the artifact, with `/` separators and no `.` or `..` parts.
    pub path: String,
    /// Unpacked size the archive states.
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// An HTML page small enough to preview.
    pub previewable: bool,
}

/// What is in one artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeArtifactContents {
    /// The artifact.
    pub artifact_id: String,
    /// Previewable pages first, the ones nearest the top before the rest.
    pub entries: Vec<ForgeArtifactEntry>,
    /// How many files it has, listed or not.
    pub total: u32,
}

/// A part of one file in an artifact. Parts are small enough for one frame of
/// the secure transport.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForgeArtifactChunk {
    /// Path in the artifact.
    pub path: String,
    /// Size of the whole unpacked file.
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Where this part starts.
    #[ts(type = "number")]
    pub offset: u64,
    /// The bytes as standard base64.
    pub data_base64: String,
    /// Where the next part starts; `None` after the last one.
    #[ts(type = "number | null")]
    pub next_offset: Option<u64>,
}
