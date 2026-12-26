//! The job artifacts of a commit's GitLab pipelines.
//!
//! A pipeline of a fork's merge request can run in the fork's project, and a
//! merged-results pipeline runs on a merge commit, so the merge request's own
//! pipeline list is read instead of asking the project for the commit.

use rein_protocol::{ForgeArtifact, ForgeArtifacts, ForgeRepoRef};
use reqwest::Method;
use serde_json::Value;

use super::{GitLabClient, runs_on_merge_result};
use crate::artifacts::{MAX_ARTIFACT_BYTES, gone, revision, too_large};
use crate::common::{lenient_datetime, optional_text, text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::http::next_link;

/// The most pipelines of one commit whose jobs are listed, newest first.
const MAX_PIPELINES: usize = 5;

/// The most merged-results pipelines whose merge commit is looked up, one
/// request each.
const MAX_MERGE_LOOKUPS: usize = 20;

/// One job's archive and the address it is downloaded from.
struct JobArchive {
    artifact: ForgeArtifact,
    download: String,
}

/// The archives of one commit.
struct Archives {
    revision: String,
    rows: Vec<JobArchive>,
    truncated: bool,
}

impl GitLabClient {
    async fn job_archives(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: Option<&str>,
    ) -> Result<Archives> {
        validate_repo(repo)?;
        let mr = self.fetch_mr(repo, number).await?;
        let revision = revision(self, repo, number, &text(&mr, "sha"), asked).await?;
        let url = format!("{}/pipelines?per_page=100", self.mr_url(repo, number));
        let response = self.http.request(Method::GET, &url, None, false).await?;
        let mut truncated = next_link(&response.headers).is_some();
        let listed = self.http.json(response)?;
        let listed = listed
            .as_array()
            .ok_or_else(|| ForgeError::Parse("invalid GitLab pipeline list".into()))?;

        let mut rows = Vec::new();
        let mut pipelines = 0;
        let mut lookups = 0;
        for pipeline in listed {
            let Some(id) = pipeline["id"].as_u64() else {
                continue;
            };
            let itself = pipeline["sha"]
                .as_str()
                .is_some_and(|sha| sha.eq_ignore_ascii_case(&revision));
            if !itself {
                if !runs_on_merge_result(pipeline) {
                    continue;
                }
                if lookups == MAX_MERGE_LOOKUPS {
                    truncated = true;
                    continue;
                }
                lookups += 1;
                if !self.merged(repo, pipeline, &revision).await? {
                    continue;
                }
            }
            if pipelines == MAX_PIPELINES {
                truncated = true;
                break;
            }
            pipelines += 1;
            let project = match pipeline["project_id"].as_u64() {
                Some(project) => format!("{}/projects/{project}", self.api),
                None => self.project_url(repo),
            };
            let jobs = match self
                .job_pages(&format!("{project}/pipelines/{id}/jobs?per_page=100"))
                .await
            {
                Ok(jobs) => jobs,
                // A pipeline this token may not read, such as one in a
                // private fork, leaves the list incomplete.
                Err(ForgeError::NotFound(_) | ForgeError::Forbidden { .. }) => {
                    truncated = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            rows.extend(
                jobs.iter()
                    .filter_map(|job| map_job_archive(job, id, &project)),
            );
        }
        Ok(Archives {
            revision,
            rows,
            truncated,
        })
    }

    /// Whether a merged-results pipeline ran on a merge of `revision`.
    async fn merged(&self, repo: &ForgeRepoRef, pipeline: &Value, revision: &str) -> Result<bool> {
        match self.check_pipeline_head(repo, pipeline, revision).await {
            Ok(()) => Ok(true),
            Err(ForgeError::Conflict(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn commit_artifacts(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: Option<&str>,
    ) -> Result<ForgeArtifacts> {
        let found = self.job_archives(repo, number, asked).await?;
        Ok(ForgeArtifacts {
            repo: repo.clone(),
            number,
            revision: found.revision,
            artifacts: found.rows.into_iter().map(|row| row.artifact).collect(),
            truncated: found.truncated,
        })
    }

    /// Downloads one job's archive. The list is read again to find it, so an
    /// id only ever reaches a job of this merge request.
    pub(super) async fn artifact_archive(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        asked: &str,
        artifact_id: &str,
    ) -> Result<Vec<u8>> {
        let found = self.job_archives(repo, number, Some(asked)).await?;
        let row = found
            .rows
            .into_iter()
            .find(|row| row.artifact.artifact_id == artifact_id)
            .ok_or_else(gone)?;
        if row
            .artifact
            .size_bytes
            .is_some_and(|size| size > MAX_ARTIFACT_BYTES as u64)
        {
            return Err(too_large());
        }
        self.http.download(&row.download, MAX_ARTIFACT_BYTES).await
    }
}

/// A job's archive, or `None` for a job that kept no files. Reports GitLab
/// reads itself (`artifacts:reports`) and the job log are not archives.
fn map_job_archive(job: &Value, pipeline: u64, project: &str) -> Option<JobArchive> {
    let id = job["id"].as_u64()?;
    let file = job["artifacts_file"].as_object()?;
    Some(JobArchive {
        artifact: ForgeArtifact {
            artifact_id: id.to_string(),
            name: text(job, "name"),
            source: Some(format!("#{pipeline}")),
            web_url: optional_text(job, "web_url"),
            size_bytes: file.get("size").and_then(Value::as_u64),
            created_at: lenient_datetime(job, "finished_at"),
            expires_at: lenient_datetime(job, "artifacts_expire_at"),
            // GitLab names no file once it is deleted, and keeps some past
            // their date.
            expired: false,
        },
        download: format!("{project}/jobs/{id}/artifacts"),
    })
}
