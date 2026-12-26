//! The artifacts of a commit's GitHub Actions runs.
//!
//! GitHub lists artifacts per run, so the commit's runs are read first. A run
//! of a `pull_request` event is listed under the pull request's own head
//! commit, not the merge commit it checked out.

use futures::StreamExt;
use rein_protocol::{ForgeArtifact, ForgeArtifacts, ForgeRepoRef};
use serde_json::Value;

use super::GitHubClient;
use crate::artifacts::{MAX_ARTIFACT_BYTES, gone, revision, too_large};
use crate::common::{lenient_datetime, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};

/// The most runs whose artifacts are listed, newest first.
const MAX_RUNS: usize = 30;

/// Runs read at the same time.
const PARALLEL_RUNS: usize = 5;

impl GitHubClient {
    async fn artifact_revision(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: Option<&str>,
    ) -> Result<String> {
        validate_repo(repo)?;
        let pull = self.fetch_pr(repo, number).await?;
        let head = pull["head"]["sha"].as_str().unwrap_or_default();
        revision(self, repo, number, head, asked).await
    }

    pub(super) async fn commit_artifacts(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: Option<&str>,
    ) -> Result<ForgeArtifacts> {
        let revision = self.artifact_revision(repo, number, asked).await?;
        let actions = format!("{}/actions", self.repo_url(repo));
        let listed = self
            .get_json(&format!("{actions}/runs?head_sha={revision}&per_page=100"))
            .await?;
        let runs = rows(&listed, "workflow_runs")?;
        let mut truncated = has_more(&listed, runs.len()) || runs.len() > MAX_RUNS;

        // Collected first, so the stream holds plain futures.
        let reads: Vec<_> = runs
            .iter()
            .filter_map(|run| Some((run, run["id"].as_u64()?)))
            .take(MAX_RUNS)
            .map(|(run, id)| {
                let url = format!("{actions}/runs/{id}/artifacts?per_page=100");
                async move { (run, self.get_json(&url).await) }
            })
            .collect();
        let mut pages = futures::stream::iter(reads).buffered(PARALLEL_RUNS);

        let mut artifacts = Vec::new();
        while let Some((run, page)) = pages.next().await {
            let page = page?;
            let found = rows(&page, "artifacts")?;
            truncated |= has_more(&page, found.len());
            artifacts.extend(found.iter().filter_map(|value| map_artifact(value, run)));
        }
        Ok(ForgeArtifacts {
            repo: repo.clone(),
            number,
            revision,
            artifacts,
            truncated,
        })
    }

    pub(super) async fn artifact_archive(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: &str,
        artifact_id: &str,
    ) -> Result<Vec<u8>> {
        if artifact_id.is_empty() || !artifact_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ForgeError::InvalidRequest(
                "a GitHub artifact id is a number".into(),
            ));
        }
        let revision = self.artifact_revision(repo, number, Some(asked)).await?;
        let url = format!("{}/actions/artifacts/{artifact_id}", self.repo_url(repo));
        let artifact = self.get_json(&url).await?;
        let ours = artifact["workflow_run"]["head_sha"]
            .as_str()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(&revision));
        if !ours || artifact["expired"].as_bool().unwrap_or(false) {
            return Err(gone());
        }
        if artifact["size_in_bytes"]
            .as_u64()
            .is_some_and(|size| size > MAX_ARTIFACT_BYTES as u64)
        {
            return Err(too_large());
        }
        self.http
            .download(&format!("{url}/zip"), MAX_ARTIFACT_BYTES)
            .await
    }
}

fn rows<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    value[key]
        .as_array()
        .ok_or_else(|| ForgeError::Parse(format!("GitHub returned no `{key}` list")))
}

/// Whether GitHub counts more rows than the page it returned.
fn has_more(value: &Value, read: usize) -> bool {
    value["total_count"]
        .as_u64()
        .is_some_and(|total| total > read as u64)
}

fn map_artifact(value: &Value, run: &Value) -> Option<ForgeArtifact> {
    Some(ForgeArtifact {
        artifact_id: value["id"].as_u64()?.to_string(),
        name: text(value, "name"),
        source: optional_text(run, "name").filter(|name| !name.is_empty()),
        web_url: optional_text(run, "html_url"),
        size_bytes: value["size_in_bytes"].as_u64(),
        created_at: lenient_datetime(value, "created_at"),
        expires_at: lenient_datetime(value, "expires_at"),
        expired: value["expired"].as_bool().unwrap_or(false),
    })
}
