//! Clones an agent starts, follows and cancels.
//!
//! The project service runs them: this module checks the URL first and marks
//! each clone with the thread that started it, in the submission id every
//! report of the clone carries.

use std::time::Duration;

use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use rein_protocol::{CloneState, ProjectClone};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use super::{Desk, Redactor, checked_name, row, service_error, structured};

/// The longest one `projects_clones` call waits, well inside the time an MCP
/// client gives a tool.
pub(super) const MAX_WAIT_SECS: u64 = 45;

/// Starts the submission id of a clone an agent started.
const CLONE_PREFIX: &str = "agent-clone:";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CloneArgs {
    url: String,
    parent: Option<String>,
    folder: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClonesArgs {
    clone_id: Option<String>,
    wait_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CancelArgs {
    clone_id: String,
}

impl Desk<'_> {
    pub(super) async fn clone_repository(
        &self,
        args: CloneArgs,
    ) -> Result<CallToolResult, ToolError> {
        let url = checked_url(&args.url, self.redactor)?;
        let name = args.name.as_deref().map(checked_name).transpose()?;
        let parent = match args.parent.as_deref().map(str::trim) {
            Some(parent) if !parent.is_empty() => {
                let parent = self.folder(parent).await?;
                self.refuse_clone_parent(&parent)?;
                Some(parent.display().to_string())
            }
            _ => None,
        };
        let submission = format!("{}{}", self.mark(), uuid::Uuid::now_v7().simple());
        let clone = self
            .projects
            .start_clone(
                url,
                parent.as_deref(),
                args.folder.as_deref(),
                name,
                Some(submission),
            )
            .await
            .map_err(service_error)?;
        Ok(self.answer(&clone))
    }

    pub(super) async fn clones(&self, args: ClonesArgs) -> Result<CallToolResult, ToolError> {
        let wait = args.wait_secs.unwrap_or_default();
        if wait > MAX_WAIT_SECS {
            return Err(ToolError::invalid(format!(
                "`wait_secs` is at most {MAX_WAIT_SECS}"
            )));
        }
        let Some(clone_id) = args.clone_id else {
            if wait > 0 {
                return Err(ToolError::invalid("`wait_secs` needs a clone_id"));
            }
            let clones = self.projects.clones();
            let text = if clones.is_empty() {
                "No clone is running or ended in the last minutes.".to_owned()
            } else {
                clones.iter().map(line).collect::<Vec<_>>().join("\n")
            };
            let rows: Vec<Value> = clones.iter().map(|clone| self.clone_row(clone)).collect();
            return Ok(structured(text, json!({"clones": rows})));
        };
        let clone = self
            .follow(clone_id.trim(), Duration::from_secs(wait))
            .await
            .ok_or_else(unknown_clone)?;
        Ok(self.answer(&clone))
    }

    pub(super) async fn cancel_clone(&self, args: CancelArgs) -> Result<CallToolResult, ToolError> {
        let clone = self.find(args.clone_id.trim()).ok_or_else(unknown_clone)?;
        if !self.started_here(&clone) {
            return Err(ToolError::tool(
                "this thread did not start that clone, so it cannot stop it",
            ));
        }
        let clone = self
            .projects
            .cancel_clone(&clone.clone_id)
            .await
            .map_err(service_error)?;
        Ok(self.answer(&clone))
    }

    fn find(&self, clone_id: &str) -> Option<ProjectClone> {
        self.projects
            .clones()
            .into_iter()
            .find(|clone| clone.clone_id == clone_id)
    }

    /// The clone once it has ended, or as it is after `wait`.
    async fn follow(&self, clone_id: &str, wait: Duration) -> Option<ProjectClone> {
        // Subscribed before the first look, so an end in between is not missed.
        let mut events = self.projects.subscribe_clones();
        let deadline = Instant::now() + wait;
        loop {
            let clone = self.find(clone_id)?;
            if clone.state != CloneState::Running || Instant::now() >= deadline {
                return Some(clone);
            }
            match tokio::time::timeout_at(deadline, events.recv()).await {
                // Any event, also one of another clone, only prompts a look.
                Ok(Ok(_) | Err(RecvError::Lagged(_))) => {}
                Ok(Err(RecvError::Closed)) => return Some(clone),
                Err(_) => return self.find(clone_id),
            }
        }
    }

    /// What starts the submission id of this thread's own clones.
    fn mark(&self) -> String {
        format!("{CLONE_PREFIX}{}:", self.caller)
    }

    fn started_here(&self, clone: &ProjectClone) -> bool {
        clone
            .submission_id
            .as_deref()
            .is_some_and(|id| id.starts_with(&self.mark()))
    }

    fn answer(&self, clone: &ProjectClone) -> CallToolResult {
        structured(line(clone), json!({"clone": self.clone_row(clone)}))
    }

    fn clone_row(&self, clone: &ProjectClone) -> Value {
        let mut value = json!({
            "clone_id": clone.clone_id,
            "url": clone.url,
            "path": clone.path,
            "state": clone.state,
            "stage": clone.stage,
            "percent": clone.percent,
            "stalled": clone.stalled,
            "reused": clone.reused,
            "started_by_this_thread": self.started_here(clone),
            "started_at": clone.started_at,
            "finished_at": clone.finished_at,
        });
        if let Some(project) = &clone.project {
            value["project"] = row(project);
        }
        if let Some(error) = &clone.error {
            value["error"] = json!(service_error(error.clone()).message);
        }
        value
    }
}

fn unknown_clone() -> ToolError {
    ToolError::tool("no clone has that clone_id; ended clones are forgotten after some minutes")
}

/// A clone in one line of text.
fn line(clone: &ProjectClone) -> String {
    let state = match clone.state {
        CloneState::Running => match clone.percent {
            Some(percent) => format!("cloning, {percent}%"),
            None => "cloning".to_owned(),
        },
        CloneState::Done if clone.reused => "already on this computer, registered".to_owned(),
        CloneState::Done => "cloned and registered".to_owned(),
        CloneState::Failed => match &clone.error {
            Some(error) => format!("failed: {}", service_error(error.clone()).message),
            None => "failed".to_owned(),
        },
        CloneState::Cancelled => "cancelled".to_owned(),
    };
    format!(
        "{} — {} into {}: {state}",
        clone.clone_id, clone.url, clone.path
    )
}

/// The URL to clone, refused when it holds a credential or names one of git's
/// transport helpers. The service checks the rest of its form.
///
/// No refusal quotes the URL.
pub(super) fn checked_url<'a>(url: &'a str, redactor: &Redactor) -> Result<&'a str, ToolError> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_control) {
        return Err(ToolError::invalid("`url` must be one repository URL"));
    }
    // `ext::sh -c ...` and its like run a program instead of reaching a host.
    if url.split_once("::").is_some_and(|(helper, _)| {
        helper
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '-' | '_'))
    }) {
        return Err(ToolError::invalid(
            "`url` cannot name a git transport helper; pass an HTTPS or SSH URL",
        ));
    }
    let has_secret = url.split_once("://").is_some_and(|(scheme, rest)| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let password = authority
            .rsplit_once('@')
            .is_some_and(|(user, _)| user.contains(':'));
        let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
        password || (web && rest.contains(['?', '#']))
    });
    if has_secret || redactor.redact(url) != url {
        return Err(ToolError::invalid(
            "`url` must not contain a password, token or query; rein clones with this computer's own git credentials",
        ));
    }
    Ok(url)
}
