//! CI artifacts behind the pull request page's Artifacts tab.
//!
//! An opened archive stays in memory for a few minutes, because a page and
//! the files it needs are read one after the other. At most
//! [`MAX_ARCHIVES`] are kept, and as many are downloaded at once.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rein_forge::ForgeError;
use rein_protocol::{ForgeArtifactChunk, ForgeArtifactContents, ForgeArtifacts, ForgeRepoRef};
use tokio::sync::{OnceCell, Semaphore};
use tokio::time::Instant;

use super::{ForgeService, ForgeServiceError};

mod archive;

use archive::Archive;

/// Archives kept, and downloaded at the same time.
const MAX_ARCHIVES: usize = 2;

/// How long an archive is kept after it was last read.
const ARCHIVE_TTL: Duration = Duration::from_secs(5 * 60);

/// The part of a file one answer carries. As base64 it stays below the
/// secure transport's 512 KiB frame.
const CHUNK_BYTES: usize = 256 * 1024;

/// Names one artifact as one account reaches it, from one pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ArchiveKey {
    account: String,
    repo: ForgeRepoRef,
    number: u32,
    revision: String,
    artifact_id: String,
}

struct Slot {
    key: ArchiveKey,
    /// Empty while it downloads, so requests for the same archive share one
    /// download.
    archive: Arc<OnceCell<Arc<Archive>>>,
    used: Instant,
}

/// The archives opened last.
pub(super) struct ArtifactCache {
    slots: Arc<Mutex<Vec<Slot>>>,
    downloads: Semaphore,
}

impl Default for ArtifactCache {
    fn default() -> Self {
        Self {
            slots: Arc::default(),
            downloads: Semaphore::new(MAX_ARCHIVES),
        }
    }
}

impl ArtifactCache {
    /// The slot for `key`, making room for it when it is new.
    fn slot(&self, key: &ArchiveKey) -> Arc<OnceCell<Arc<Archive>>> {
        let mut slots = lock(&self.slots);
        let now = Instant::now();
        // Only the expiry task can leave the cache empty between calls.
        // Check before pruning or eviction: replacing the last slot must
        // not start a second task. Both transitions hold the same lock.
        if slots.is_empty() {
            self.expire_later(now + ARCHIVE_TTL);
        }
        slots.retain(|slot| now.duration_since(slot.used) < ARCHIVE_TTL);
        if let Some(slot) = slots.iter_mut().find(|slot| slot.key == *key) {
            slot.used = now;
            return Arc::clone(&slot.archive);
        }
        while slots.len() >= MAX_ARCHIVES {
            let Some(oldest) = slots
                .iter()
                .enumerate()
                .min_by_key(|(_, slot)| slot.used)
                .map(|(index, _)| index)
            else {
                break;
            };
            slots.remove(oldest);
        }
        let archive = Arc::new(OnceCell::new());
        slots.push(Slot {
            key: key.clone(),
            archive: Arc::clone(&archive),
            used: now,
        });
        archive
    }

    /// Frees archives nobody reads any more, without waiting for a request.
    fn expire_later(&self, mut deadline: Instant) {
        let slots = Arc::downgrade(&self.slots);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep_until(deadline).await;
                let Some(slots) = slots.upgrade() else {
                    return;
                };
                let mut slots = lock(&slots);
                let now = Instant::now();
                slots.retain(|slot| now.duration_since(slot.used) < ARCHIVE_TTL);
                let Some(oldest) = slots.iter().map(|slot| slot.used).min() else {
                    return;
                };
                deadline = oldest + ARCHIVE_TTL;
            }
        });
    }
}

fn lock(slots: &Mutex<Vec<Slot>>) -> std::sync::MutexGuard<'_, Vec<Slot>> {
    slots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One artifact of one commit of a pull request.
#[derive(Clone, Copy, Debug)]
pub struct ArtifactRef<'a> {
    /// Account to use, or the one that matches the repository.
    pub account_id: Option<&'a str>,
    /// Repository.
    pub repo: &'a ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// The commit it was made from.
    pub revision: &'a str,
    /// The forge's id for it.
    pub artifact_id: &'a str,
}

impl ForgeService {
    /// The artifacts of one commit of a PR; its head without `revision`.
    pub async fn list_artifacts(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        revision: Option<&str>,
    ) -> Result<ForgeArtifacts, ForgeServiceError> {
        let (_account, artifacts) = self
            .with_client(account_id, repo, |client| async move {
                client.list_artifacts(repo, number, revision).await
            })
            .await?;
        Ok(artifacts)
    }

    /// What is in one artifact.
    pub async fn artifact_contents(
        &self,
        artifact: ArtifactRef<'_>,
    ) -> Result<ForgeArtifactContents, ForgeServiceError> {
        let archive = self.archive(artifact).await?;
        Ok(ForgeArtifactContents {
            artifact_id: artifact.artifact_id.to_owned(),
            entries: archive.entries(),
            total: archive.total(),
        })
    }

    /// The part of one file that starts at `offset`.
    pub async fn read_artifact(
        &self,
        artifact: ArtifactRef<'_>,
        path: &str,
        offset: u64,
    ) -> Result<ForgeArtifactChunk, ForgeServiceError> {
        let archive = self.archive(artifact).await?;
        let name = path.to_owned();
        let bytes = blocking(move || archive.read(&name)).await?;
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| *start <= bytes.len())
            .ok_or_else(|| {
                ForgeError::InvalidRequest("the offset is past the end of the file".into())
            })?;
        let end = bytes.len().min(start + CHUNK_BYTES);
        Ok(ForgeArtifactChunk {
            path: path.to_owned(),
            size_bytes: bytes.len() as u64,
            offset,
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes[start..end]),
            next_offset: (end < bytes.len()).then_some(end as u64),
        })
    }

    /// The archive, downloaded unless it was opened just before.
    async fn archive(&self, artifact: ArtifactRef<'_>) -> Result<Arc<Archive>, ForgeServiceError> {
        let ArtifactRef {
            account_id,
            repo,
            number,
            revision,
            artifact_id,
        } = artifact;
        // Resolved again each time, so an archive is not served for an
        // account that has been removed.
        let (account, _client) = self.resolve_client(account_id, repo)?;
        let slot = self.artifacts.slot(&ArchiveKey {
            account: account.clone(),
            repo: repo.clone(),
            number,
            revision: revision.to_owned(),
            artifact_id: artifact_id.to_owned(),
        });
        let archive = slot
            .get_or_try_init(|| async {
                let _permit = self.artifacts.downloads.acquire().await.map_err(|_| {
                    ForgeServiceError::Local("artifact downloads are closed".into())
                })?;
                let (_, bytes) = self
                    .with_client(Some(&account), repo, |client| async move {
                        client
                            .download_artifact(repo, number, revision, artifact_id)
                            .await
                    })
                    .await?;
                let archive = blocking(move || Archive::open(bytes)).await?;
                Ok::<_, ForgeServiceError>(Arc::new(archive))
            })
            .await?;
        Ok(Arc::clone(archive))
    }
}

/// Unpacks off the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ForgeError> + Send + 'static,
) -> Result<T, ForgeServiceError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ForgeServiceError::Local(format!("could not read the artifact: {error}")))?
        .map_err(ForgeServiceError::from)
}

#[cfg(test)]
mod tests;
