//! `threads_list` with a `machine` that is another of the account's
//! computers.
//!
//! The provider has already checked this computer's `thread_coordination`
//! switch and the calling turn. The other computer checks its own switch and
//! chooses, redacts and bounds what it sends (`subagents/listing.rs`). Only
//! listing travels: its threads cannot be read, messaged or stopped from here.

use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, structured};
use super::find::{DEFAULT_LIMIT, MAX_LIMIT};
use super::parse_args;
use crate::subagents::RemoteThreads;
use crate::subagents::wire::{RemoteThreadStatus, RemoteThreadsQuery};

/// `threads_list`'s arguments, as its schema has them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    project: Option<String>,
    /// Read before the rest, to tell whose threads are asked for.
    #[serde(rename = "machine")]
    _machine: serde::de::IgnoredAny,
    status: Option<RemoteThreadStatus>,
    include_settled: Option<bool>,
    include_archived: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

impl Args {
    fn query(self) -> Result<RemoteThreadsQuery, ToolError> {
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(ToolError::invalid(format!(
                "limit must be 1 to {MAX_LIMIT}"
            )));
        }
        Ok(RemoteThreadsQuery {
            project: self.project,
            status: self.status,
            exclude_settled: self.include_settled == Some(false),
            include_archived: self.include_archived == Some(true),
            limit,
            offset: self.offset.unwrap_or(0),
        })
    }
}

impl AgentToolsProvider {
    /// Answers a `threads_list` call that names another computer. `None` when
    /// it names none or this one, so the caller lists its own threads.
    pub(super) async fn remote_threads_list(
        &self,
        args: &Value,
    ) -> Option<Result<CallToolResult, ToolError>> {
        let machine = args.get("machine")?.as_str()?.trim().to_owned();
        if machine.is_empty() || machine == self.host.as_str() {
            return None;
        }
        let subagents = self.subagents.as_ref()?;
        match subagents.is_this_computer(&machine) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(error) => return Some(Err(ToolError::invalid(error.to_string()))),
        }
        let query = match parse_args::<Args>(args).and_then(Args::query) {
            Ok(query) => query,
            Err(error) => return Some(Err(error)),
        };
        let next = query.offset.saturating_add(query.limit);
        Some(
            subagents
                .remote_threads(&machine, query)
                .await
                .map(|threads| answer(&threads, next))
                .map_err(|error| ToolError::tool(error.to_string())),
        )
    }
}

/// The page in the shape a local `threads_list` has. Each row's `machine` is
/// the computer the link authenticated, not anything it said.
fn answer(found: &RemoteThreads, next: usize) -> CallToolResult {
    let mut rows = Vec::with_capacity(found.page.threads.len());
    let mut lines = vec![format!(
        "Threads on {}. They can be listed from here, not read or messaged.",
        found.name
    )];
    for thread in &found.page.threads {
        let mut row = json!(thread);
        row["machine"] = json!(found.host);
        rows.push(row);
        lines.push(format!(
            "{} — {} [{}] {} · {}",
            thread.thread_id,
            thread.title,
            thread.state,
            thread.harness.replace('_', "-"),
            thread.workspace_path
        ));
    }
    if rows.is_empty() {
        lines.push("No threads match.".to_owned());
    }
    let mut value = json!({
        "threads": rows,
        "projects": found.page.projects,
        "machine": {"machine": found.host, "name": found.name, "threads_listable": true, "threads_controllable": false},
    });
    if found.page.more {
        value["next"] = json!({"machine": found.host, "offset": next});
        lines.push(format!("More threads: pass offset {next}."));
    }
    structured(lines.join("\n"), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagents::wire::RemoteThreadsPage;
    use rein_mcp::types::Content;
    use rein_protocol::HostId;

    fn studio(page: Value) -> RemoteThreads {
        RemoteThreads {
            host: HostId::new("host_studio"),
            name: "Studio".into(),
            page: serde_json::from_value::<RemoteThreadsPage>(page).expect("page"),
        }
    }

    fn text(result: &CallToolResult) -> &str {
        match &result.content[0] {
            Content::Text { text } => text,
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn a_remote_page_has_the_local_shape_and_names_its_computer() {
        let result = answer(
            &studio(json!({
                "threads": [{
                    "thread_id": "th_1",
                    "machine": "host_forged",
                    "title": "Tune the build",
                    "state": "done",
                    "working": false,
                    "needs_attention": false,
                    "harness": "claude_code",
                    "model": "default",
                    "workspace_path": "/code/api",
                    "last_activity": "2026-12-26T10:00:00Z",
                }],
                "projects": [{"project_id": "p1", "name": "api", "path": "/code/api"}],
                "more": true,
            })),
            20,
        );
        let value = result.structured_content.as_ref().expect("json");
        assert_eq!(value["threads"][0]["thread_id"], "th_1");
        assert_eq!(value["threads"][0]["machine"], "host_studio");
        assert_eq!(value["projects"][0]["name"], "api");
        assert_eq!(
            value["next"],
            json!({"machine": "host_studio", "offset": 20})
        );
        let text = text(&result);
        assert!(text.contains("Threads on Studio."), "{text}");
        assert!(text.contains("claude-code · /code/api"), "{text}");
        assert!(text.contains("pass offset 20"), "{text}");
    }

    #[test]
    fn an_empty_page_says_so() {
        let result = answer(&studio(json!({"threads": []})), 20);
        assert!(text(&result).contains("No threads match."));
        let value = result.structured_content.expect("json");
        assert!(value.get("next").is_none());
    }

    #[test]
    fn arguments_become_the_query_the_other_computer_answers() {
        let query = parse_args::<Args>(&json!({
            "machine": "Studio",
            "status": "needs_attention",
            "include_settled": false,
            "include_archived": true,
            "offset": 40,
        }))
        .and_then(Args::query)
        .expect("query");
        assert_eq!(
            query,
            RemoteThreadsQuery {
                project: None,
                status: Some(RemoteThreadStatus::NeedsAttention),
                exclude_settled: true,
                include_archived: true,
                limit: DEFAULT_LIMIT,
                offset: 40,
            }
        );
        for refused in [
            json!({"machine": "Studio", "limit": 0}),
            json!({"machine": "Studio", "limit": MAX_LIMIT + 1}),
            json!({"machine": "Studio", "status": "later"}),
            json!({"machine": "Studio", "other": 1}),
        ] {
            assert!(
                parse_args::<Args>(&refused).and_then(Args::query).is_err(),
                "{refused}"
            );
        }
    }
}
