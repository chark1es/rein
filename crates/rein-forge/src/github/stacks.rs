//! GitHub's side of a pull request stack: the reads that find it, and moving a
//! layer onto another base branch.

use std::fmt::Write as _;

use rein_protocol::{ForgeRepoRef, ForgeStackLayer};
use serde_json::{Map, Value, json};

use super::GitHubClient;
use crate::common::{text, validate_repo};
use crate::error::{ForgeError, Result};
use crate::pulls::full_sha;
use crate::signals::optional;
use crate::stacks::{MergedPull, StackPull, StackPulls, StackRead};

/// Pages of 100 open pull requests read at most.
const OPEN_PAGES: usize = 10;

const PULLS: &str = r#"
query($owner: String!, $repo: String!, $after: String, $first: Boolean!) {
  repository(owner: $owner, name: $repo) {
    defaultBranchRef { name }
    open: pullRequests(
      states: OPEN, first: 100, after: $after, orderBy: {field: CREATED_AT, direction: ASC}
    ) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        title
        isDraft
        isCrossRepository
        headRefName
        headRefOid
        baseRefName
        headRef { refUpdateRule { allowsForcePushes } }
      }
    }
    merged: pullRequests(
      states: MERGED, first: 100, orderBy: {field: UPDATED_AT, direction: DESC}
    ) @include(if: $first) {
      nodes {
        number
        isCrossRepository
        headRefName
        headRefOid
        baseRefName
        headRef { target { oid } refUpdateRule { allowsForcePushes } }
      }
    }
  }
}"#;

impl GitHubClient {
    pub(super) async fn stack_around(&self, repo: &ForgeRepoRef, number: u32) -> Result<StackRead> {
        validate_repo(repo)?;
        let pulls = self.stack_pulls(repo).await?;
        let mut read = pulls.stack(repo, number)?;
        if read.stack.layers.len() > 1 || read.stack.merged_base.is_some() {
            // Only a hint for the page: a restack works it out from the
            // commits themselves.
            let behind = self.behind(repo, &read.stack.layers).await.map(Some);
            if let Some(behind) = optional("stack freshness", behind)? {
                for (layer, behind) in read.stack.layers.iter_mut().zip(behind) {
                    layer.behind = layer.behind.or(behind);
                }
            }
        }
        Ok(read)
    }

    async fn stack_pulls(&self, repo: &ForgeRepoRef) -> Result<StackPulls> {
        let mut pulls = StackPulls::default();
        let mut after = Value::Null;
        for page in 0..OPEN_PAGES {
            let data = self
                .action_data(
                    PULLS,
                    json!({
                        "owner": repo.owner,
                        "repo": repo.repo,
                        "after": after,
                        "first": page == 0,
                    }),
                )
                .await?;
            let repository = &data["repository"];
            let default_branch = repository["defaultBranchRef"]["name"].as_str();
            for node in nodes(&repository["open"])? {
                if let Some(pull) = open_pull(node, default_branch)? {
                    pulls.open.push(pull);
                }
            }
            if page == 0 {
                for node in nodes(&repository["merged"])? {
                    pulls.merged.extend(merged_pull(node, default_branch));
                }
            }
            let info = &repository["open"]["pageInfo"];
            if info["hasNextPage"].as_bool() != Some(true) {
                pulls.complete = true;
                break;
            }
            after = info["endCursor"].clone();
            if !after.is_string() {
                return Err(ForgeError::Parse(
                    "GitHub named no next page of pull requests".into(),
                ));
            }
        }
        Ok(pulls)
    }

    /// Whether each layer's base has commits the layer does not.
    async fn behind(
        &self,
        repo: &ForgeRepoRef,
        layers: &[ForgeStackLayer],
    ) -> Result<Vec<Option<bool>>> {
        let mut variables = Map::from_iter([
            ("owner".to_owned(), json!(repo.owner)),
            ("repo".to_owned(), json!(repo.repo)),
        ]);
        let mut parameters = String::new();
        let mut fields = String::new();
        for (index, layer) in layers.iter().enumerate() {
            variables.insert(format!("h{index}"), json!(layer.head_branch));
            let _ = write!(parameters, ", $h{index}: String!");
            let _ = write!(
                fields,
                " l{index}: pullRequest(number: {}) \
                 {{ baseRef {{ compare(headRef: $h{index}) {{ behindBy }} }} }}",
                layer.number
            );
        }
        let query = format!(
            "query($owner: String!, $repo: String!{parameters}) \
             {{ repository(owner: $owner, name: $repo) {{{fields} }} }}"
        );
        let data = self.action_data(&query, Value::Object(variables)).await?;
        Ok((0..layers.len())
            .map(|index| {
                data["repository"][format!("l{index}")]["baseRef"]["compare"]["behindBy"]
                    .as_u64()
                    .map(|commits| commits > 0)
            })
            .collect())
    }

    /// Moves an open pull request from the base branch `from` onto `to`.
    ///
    /// GitHub does this itself when it deletes a merged branch, so a pull
    /// request that is already there is fine: `false` says nothing was sent.
    pub(super) async fn retarget_pull(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        from: &str,
        to: &str,
    ) -> Result<bool> {
        validate_repo(repo)?;
        let url = format!("{}/pulls/{number}", self.repo_url(repo));
        let pull = self.http.get_json_fresh(&url).await?;
        let base = pull["base"]["ref"].as_str().unwrap_or_default();
        if pull["state"].as_str() != Some("open") {
            return Err(ForgeError::Conflict(format!(
                "{}#{number} is not open any more",
                repo.full_name()
            )));
        }
        if base == to {
            return Ok(false);
        }
        if base != from {
            return Err(ForgeError::Conflict(format!(
                "{}#{number} merges into {base} now, not {from}, so it was left there",
                repo.full_name()
            )));
        }
        let moved = self.http.patch_json(&url, &json!({"base": to})).await?;
        if moved["base"]["ref"].as_str() == Some(to) {
            Ok(true)
        } else {
            Err(ForgeError::Parse(format!(
                "GitHub did not confirm that {}#{number} merges into {to}",
                repo.full_name()
            )))
        }
    }
}

fn nodes(connection: &Value) -> Result<&Vec<Value>> {
    connection["nodes"]
        .as_array()
        .ok_or_else(|| ForgeError::Parse("GitHub returned no pull request list".into()))
}

/// An open pull request, or `None` for one from a fork.
fn open_pull(node: &Value, default_branch: Option<&str>) -> Result<Option<StackPull>> {
    if node["isCrossRepository"].as_bool() != Some(false) {
        return Ok(None);
    }
    let missing = || ForgeError::Parse("GitHub returned an incomplete pull request".into());
    let head_branch = text(node, "headRefName");
    let base_branch = text(node, "baseRefName");
    if head_branch.is_empty() || base_branch.is_empty() {
        return Err(missing());
    }
    Ok(Some(StackPull {
        number: number(node).ok_or_else(missing)?,
        title: text(node, "title"),
        draft: node["isDraft"].as_bool() == Some(true),
        head_sha: full_sha(node["headRefOid"].as_str().unwrap_or_default())
            .map_err(|_| missing())?,
        long_lived: long_lived(node, default_branch),
        head_branch,
        base_branch,
    }))
}

/// Whether the pull request's branch is the default one, or one whose rules
/// refuse the force push a layer needs.
fn long_lived(node: &Value, default_branch: Option<&str>) -> bool {
    default_branch.is_some() && node["headRefName"].as_str() == default_branch
        || node["headRef"]["refUpdateRule"]["allowsForcePushes"].as_bool() == Some(false)
}

/// A merged pull request, or `None` for one that was never a layer.
fn merged_pull(node: &Value, default_branch: Option<&str>) -> Option<MergedPull> {
    if node["isCrossRepository"].as_bool() != Some(false) || long_lived(node, default_branch) {
        return None;
    }
    Some(MergedPull {
        number: number(node)?,
        head_branch: text(node, "headRefName"),
        head_sha: full_sha(node["headRefOid"].as_str()?).ok()?,
        base_branch: text(node, "baseRefName"),
        branch_sha: node["headRef"]["target"]["oid"].as_str().map(str::to_owned),
    })
}

fn number(node: &Value) -> Option<u32> {
    node["number"]
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
}
