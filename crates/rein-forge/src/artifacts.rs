//! What the forge clients share to list and download a pull request's CI
//! artifacts.

use rein_protocol::{ForgeKind, ForgeRepoRef};

use crate::Forge;
use crate::error::{ForgeError, Result};

/// The largest artifact archive a client downloads.
pub(crate) const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

/// The commit whose artifacts are read: `asked`, or the head.
///
/// `asked` must be the head or one of the pull request's commits, so an
/// artifact request reaches nothing else in the repository.
pub(crate) async fn revision(
    client: &dyn Forge,
    repo: &ForgeRepoRef,
    number: u32,
    head: &str,
    asked: Option<&str>,
) -> Result<String> {
    let head = head.trim().to_ascii_lowercase();
    if head.is_empty() {
        return Err(ForgeError::Parse("the pull request has no head SHA".into()));
    }
    let Some(asked) = asked.map(|sha| sha.trim().to_ascii_lowercase()) else {
        return Ok(head);
    };
    if asked == head {
        return Ok(head);
    }
    let commits = client.list_commits(repo, number).await?;
    if commits
        .commits
        .iter()
        .any(|commit| commit.sha.eq_ignore_ascii_case(&asked))
    {
        return Ok(asked);
    }
    Err(ForgeError::NotFound(format!(
        "that commit is not one of the commits read for pull request #{number}; refresh the page"
    )))
}

/// The error for an artifact that is not (or no longer) there.
pub(crate) fn gone() -> ForgeError {
    ForgeError::NotFound(
        "the forge no longer has this artifact, or it is not from this commit".into(),
    )
}

/// The error for an artifact larger than [`MAX_ARTIFACT_BYTES`].
pub(crate) fn too_large() -> ForgeError {
    ForgeError::TooLarge(format!(
        "the artifact is larger than the {} MiB rein opens; download it on the forge's website",
        MAX_ARTIFACT_BYTES / (1024 * 1024)
    ))
}

/// The error for a forge whose artifacts rein does not read.
pub(crate) fn unsupported(kind: ForgeKind) -> ForgeError {
    ForgeError::Unsupported(format!(
        "rein cannot read CI artifacts on {} yet; open them on the forge's website",
        kind.display_name()
    ))
}
