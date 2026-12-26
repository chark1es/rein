//! `threads_list` and `threads_search`.

use std::collections::HashMap;
use std::path::Path;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{Project, ThreadFilter, ThreadId, ThreadSearchHitKind, ThreadSummary};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, structured};
use super::{is_working, parse_args};
use crate::compaction::mask::mask_all;
use crate::thread_search::{MAX_LIMIT as MAX_HITS, SearchQuery};

pub(super) const DEFAULT_LIMIT: usize = 20;
pub(super) const MAX_LIMIT: usize = 50;
pub(super) const MAX_SEARCH_LIMIT: usize = 30;
pub(super) const MAX_QUERY_CHARS: usize = 500;
/// Message pages one search reads while nothing it found passes the filters.
const MAX_SEARCH_PAGES: usize = 4;
/// Project names an error lists.
const LISTED_PROJECTS: usize = 20;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Working,
    NeedsAttention,
    Idle,
}

impl Status {
    fn holds(self, summary: &ThreadSummary) -> bool {
        match self {
            Self::Working => is_working(summary),
            Self::NeedsAttention => summary.needs_attention,
            Self::Idle => !is_working(summary) && !summary.needs_attention,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project: Option<String>,
    machine: Option<String>,
    status: Option<Status>,
    include_settled: Option<bool>,
    include_archived: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: Option<String>,
    project: Option<String>,
    branch: Option<String>,
    title: Option<String>,
    pull_request: Option<String>,
    machine: Option<String>,
    limit: Option<usize>,
    before_seq: Option<u64>,
}

/// A thread a search found and what in it matched.
struct Found {
    thread_id: ThreadId,
    matches: Vec<Value>,
}

fn checked_limit(limit: Option<usize>, max: usize) -> Result<usize, ToolError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=max).contains(&limit) {
        return Err(ToolError::invalid(format!("limit must be 1 to {max}")));
    }
    Ok(limit)
}

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Whether `path` is `folder` or inside it, by whole path components.
fn inside(path: &str, folder: &str) -> bool {
    !folder.is_empty() && Path::new(path).starts_with(folder)
}

/// A pull request as thread search reads one: `owner/repo#12` for a URL, and
/// anything else as written.
fn pull_request_term(raw: &str) -> String {
    let raw = raw.trim();
    let Some((_, rest)) = raw.split_once("://") else {
        return raw.to_owned();
    };
    let parts: Vec<&str> = rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split('/')
        .filter(|part| !part.is_empty() && *part != "-")
        .collect();
    let marker = parts
        .iter()
        .position(|part| matches!(*part, "pull" | "pulls" | "merge_requests" | "pullrequest"));
    match marker {
        // host / owner… / repo / marker / number
        Some(at) if at >= 3 && parts.len() > at + 1 => {
            format!("{}#{}", parts[1..at].join("/"), parts[at + 1])
        }
        _ => raw.to_owned(),
    }
}

/// A cut excerpt without the partial words at its cut ends: half a credential
/// is one the redactor cannot recognize.
fn whole_words(snippet: &str) -> String {
    let mut text = snippet;
    let cut_start = text.starts_with('…');
    let cut_end = text.chars().count() > 1 && text.ends_with('…');
    if cut_start {
        text = text.split_once(' ').map_or("", |(_, rest)| rest);
    }
    if cut_end {
        text = text.rsplit_once(' ').map_or("", |(rest, _)| rest);
    }
    format!(
        "{}{text}{}",
        if cut_start { "…" } else { "" },
        if cut_end { "…" } else { "" }
    )
}

impl AgentToolsProvider {
    /// The person's top-level threads, most recently active first.
    async fn top_level_threads(&self) -> Vec<ThreadSummary> {
        self.manager
            .list_threads(&ThreadFilter {
                include_snoozed: true,
                ..ThreadFilter::default()
            })
            .await
    }

    pub(super) async fn registered_projects(&self) -> Vec<Project> {
        match &self.projects {
            Some(projects) => projects.list().await,
            None => Vec::new(),
        }
    }

    /// The registered project a call names by id, folder or name.
    pub(super) async fn project_named(&self, wanted: &str) -> Result<Project, ToolError> {
        let wanted = wanted.trim();
        let projects = self.registered_projects().await;
        if let Some(project) = projects.iter().find(|project| {
            project.id == wanted
                || (!wanted.is_empty() && Path::new(&project.path) == Path::new(wanted))
        }) {
            return Ok(project.clone());
        }
        let named: Vec<&Project> = projects
            .iter()
            .filter(|project| project.name.eq_ignore_ascii_case(wanted))
            .collect();
        match named.as_slice() {
            [project] => Ok((*project).clone()),
            [] => Err(ToolError::tool(format!(
                "no registered project `{wanted}`; projects: {}",
                if projects.is_empty() {
                    "none".to_owned()
                } else {
                    projects
                        .iter()
                        .take(LISTED_PROJECTS)
                        .map(|project| project.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ))),
            several => Err(ToolError::invalid(format!(
                "several projects are named {wanted}; pass one by id: {}",
                several
                    .iter()
                    .map(|project| format!("{} ({})", project.id, project.path))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Whether a thread works in `folder`: in it, in a checkout the sidebar
    /// groups with it, or in a worktree made from it.
    async fn works_in(&self, summary: &ThreadSummary, folder: &str) -> bool {
        if inside(&summary.workspace_path, folder)
            || summary
                .project_path
                .as_deref()
                .is_some_and(|path| inside(path, folder))
        {
            return true;
        }
        let identity = self
            .manager
            .thread_meta(&summary.thread_id)
            .await
            .and_then(|meta| meta.worktree_identity);
        identity.is_some_and(|identity| {
            let common = Path::new(&identity.common_dir);
            let checkout = if common.file_name().is_some_and(|name| name == ".git") {
                common.parent()
            } else {
                Some(common)
            };
            checkout.is_some_and(|checkout| checkout.starts_with(folder))
        })
    }

    pub(super) async fn threads_list(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        if let Some(answer) = self.remote_threads_list(args).await {
            return answer;
        }
        let args: ListArgs = parse_args(args)?;
        self.check_machine(args.machine.as_deref())?;
        let limit = checked_limit(args.limit, MAX_LIMIT)?;
        let offset = args.offset.unwrap_or(0);
        let project = match trimmed(args.project.as_deref()) {
            Some(wanted) => Some(self.project_named(wanted).await?),
            None => None,
        };
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        let mut passed = 0usize;
        let mut more = false;
        for summary in self.top_level_threads().await {
            // An archived thread's section reads Settled, but it answers to
            // its own switch.
            let left_out = if summary.lifecycle.archived_at.is_some() {
                args.include_archived != Some(true)
            } else {
                args.include_settled == Some(false)
                    && summary.lifecycle.section == Some(rein_protocol::ThreadSection::Settled)
            };
            if left_out || args.status.is_some_and(|status| !status.holds(&summary)) {
                continue;
            }
            if let Some(project) = &project
                && !self.works_in(&summary, &project.path).await
            {
                continue;
            }
            let current = &summary.thread_id == caller;
            if !current
                && self
                    .authorized_target(scope, &summary.thread_id)
                    .await
                    .is_err()
            {
                continue;
            }
            passed += 1;
            if passed <= offset {
                continue;
            }
            if rows.len() == limit {
                more = true;
                break;
            }
            let mut row = self.brief(&summary);
            if current {
                row["current"] = json!(true);
            }
            rows.push(row);
            lines.push(self.line(&summary));
        }
        let projects: Vec<Value> = self
            .registered_projects()
            .await
            .iter()
            .map(|project| {
                json!({
                    "project_id": project.id,
                    "name": project.name,
                    "path": project.path,
                    "git": project.git,
                })
            })
            .collect();
        let mut machines = vec![json!({
            "machine": self.host,
            "current": true,
            "online": true,
            "threads_reachable": true,
            "threads_controllable": true,
            "threads_listable": true,
            "thread_listing": "local",
        })];
        machines.extend(
            self.other_computers()
                .into_iter()
                .map(|(name, host, online)| {
                    json!({
                        "machine": host,
                        "name": name,
                        "online": online,
                        "threads_reachable": online,
                        "threads_controllable": false,
                        "threads_listable": online,
                        "thread_listing": if online { "requires_remote_opt_in" } else { "offline" },
                    })
                }),
        );
        let mut answer = json!({"threads": rows, "projects": projects, "machines": machines});
        if more {
            let next = offset + limit;
            answer["next"] = json!({"offset": next});
            lines.push(format!("More threads: pass offset {next}."));
        }
        if lines.is_empty() {
            lines.push("No threads match.".to_owned());
        }
        Ok(structured(lines.join("\n"), answer))
    }

    pub(super) async fn threads_search(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: SearchArgs = parse_args(args)?;
        self.check_machine(args.machine.as_deref())?;
        let limit = checked_limit(args.limit, MAX_SEARCH_LIMIT)?;
        let query = trimmed(args.query.as_deref());
        let branch = trimmed(args.branch.as_deref()).map(SearchQuery::parse);
        let title = trimmed(args.title.as_deref()).map(SearchQuery::parse);
        let pull_request = trimmed(args.pull_request.as_deref()).map(pull_request_term);
        let project = trimmed(args.project.as_deref());
        if query.is_none()
            && branch.is_none()
            && title.is_none()
            && pull_request.is_none()
            && project.is_none()
        {
            return Err(ToolError::invalid(
                "pass query, project, branch, title or pull_request",
            ));
        }
        if query.is_some_and(|query| query.chars().count() > MAX_QUERY_CHARS) {
            return Err(ToolError::invalid(format!(
                "query must be at most {MAX_QUERY_CHARS} characters"
            )));
        }
        if args.before_seq.is_some() && query.is_none() {
            return Err(ToolError::invalid("before_seq continues a query"));
        }
        let project = match project {
            Some(wanted) => Some(self.project_named(wanted).await?),
            None => None,
        };
        let linked = match &pull_request {
            Some(term) => Some(self.linked_threads(term).await?),
            None => None,
        };

        // The threads the filters leave, most recently active first.
        let mut order = Vec::new();
        let mut candidates: HashMap<ThreadId, ThreadSummary> = HashMap::new();
        for summary in self.top_level_threads().await {
            if branch.as_ref().is_some_and(|branch| {
                !summary
                    .branch
                    .as_deref()
                    .is_some_and(|name| branch.matches(name))
            }) || title
                .as_ref()
                .is_some_and(|title| !title.matches(&summary.title))
                || linked
                    .as_ref()
                    .is_some_and(|linked| !linked.contains_key(&summary.thread_id))
            {
                continue;
            }
            if let Some(project) = &project
                && !self.works_in(&summary, &project.path).await
            {
                continue;
            }
            if &summary.thread_id != caller
                && self
                    .authorized_target(scope, &summary.thread_id)
                    .await
                    .is_err()
            {
                continue;
            }
            order.push(summary.thread_id.clone());
            candidates.insert(summary.thread_id.clone(), summary);
        }

        let mut found: Vec<Found> = Vec::new();
        // A continued search repeats nothing the first answer already gave.
        let mut more_threads = false;
        if args.before_seq.is_none() {
            let words = query.map(SearchQuery::parse);
            for thread_id in &order {
                let summary = &candidates[thread_id];
                let facts = format!(
                    "{} {} {} {}",
                    summary.title,
                    summary.branch.as_deref().unwrap_or_default(),
                    summary.project_path.as_deref().unwrap_or_default(),
                    summary.workspace_path
                );
                if words.as_ref().is_some_and(|words| !words.matches(&facts)) {
                    continue;
                }
                if found.len() == limit {
                    more_threads = true;
                    break;
                }
                let mut matches = Vec::new();
                if words.is_some() {
                    matches.push(json!({"in": "thread"}));
                }
                if let Some(label) = linked.as_ref().and_then(|linked| linked.get(thread_id)) {
                    matches.push(json!({"in": "pull_request", "text": label}));
                }
                found.push(Found {
                    thread_id: thread_id.clone(),
                    matches,
                });
            }
        }
        let mut next = None;
        if let Some(query) = query {
            let mut before = args.before_seq;
            for _ in 0..MAX_SEARCH_PAGES {
                let page = self
                    .manager
                    .search_threads(
                        query,
                        before,
                        Some(u32::try_from(limit).unwrap_or(MAX_HITS)),
                    )
                    .await
                    .map_err(|_| ToolError::tool("Could not search messages"))?;
                let mut added = false;
                for hit in page.hits {
                    if !candidates.contains_key(&hit.thread_id) {
                        continue;
                    }
                    added = true;
                    let row = match hit.kind {
                        ThreadSearchHitKind::PullRequest => {
                            json!({"in": "pull_request", "text": hit.snippet})
                        }
                        ThreadSearchHitKind::Message => json!({
                            "in": "message",
                            "role": hit.role,
                            "text": mask_all(&whole_words(&hit.snippet), Some(&*self.redactor)),
                        }),
                    };
                    match found.iter_mut().find(|row| row.thread_id == hit.thread_id) {
                        Some(known) => known.matches.push(row),
                        None => found.push(Found {
                            thread_id: hit.thread_id,
                            matches: vec![row],
                        }),
                    }
                }
                next = page.next_before_seq;
                before = next;
                if added || next.is_none() {
                    break;
                }
            }
        }

        let mut rows = Vec::with_capacity(found.len());
        let mut lines = Vec::with_capacity(found.len());
        for hit in &found {
            let summary = &candidates[&hit.thread_id];
            let mut row = self.brief(summary);
            row["matches"] = json!(hit.matches);
            if &hit.thread_id == caller {
                row["current"] = json!(true);
            }
            rows.push(row);
            let excerpt = hit
                .matches
                .iter()
                .find_map(|matched| matched["text"].as_str())
                .map(|text| format!(": {text}"))
                .unwrap_or_default();
            lines.push(format!("{}{excerpt}", self.line(summary)));
        }
        let mut answer = json!({"threads": rows});
        if more_threads {
            answer["more_threads"] = json!(true);
            lines.push("More threads match by title or folder; narrow the search.".to_owned());
        }
        if let Some(before) = next {
            answer["next"] = json!({"before_seq": before});
            lines.push(format!(
                "Older messages may match: pass before_seq {before}."
            ));
        }
        if lines.is_empty() {
            lines.push("No thread matches.".to_owned());
        }
        Ok(structured(lines.join("\n"), answer))
    }

    /// The threads linked to a pull request, with the link as written.
    async fn linked_threads(&self, term: &str) -> Result<HashMap<ThreadId, String>, ToolError> {
        let page = self
            .manager
            .search_threads(term, None, Some(MAX_HITS))
            .await
            .map_err(|_| ToolError::tool("Could not search pull requests"))?;
        Ok(page
            .hits
            .into_iter()
            .filter(|hit| hit.kind == ThreadSearchHitKind::PullRequest)
            .map(|hit| (hit.thread_id, hit.snippet))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_url_becomes_the_form_search_reads() {
        for (raw, term) in [
            ("https://github.com/acme/api/pull/42", "acme/api#42"),
            (
                "https://github.com/acme/api/pull/42/files?w=1",
                "acme/api#42",
            ),
            (
                "https://gitlab.com/group/sub/api/-/merge_requests/7",
                "group/sub/api#7",
            ),
            ("acme/api#42", "acme/api#42"),
            (" #42 ", "#42"),
            ("42", "42"),
            ("https://github.com/acme/api", "https://github.com/acme/api"),
        ] {
            assert_eq!(pull_request_term(raw), term);
        }
    }

    #[test]
    fn a_cut_excerpt_drops_the_words_it_cut() {
        assert_eq!(whole_words("whole text"), "whole text");
        assert_eq!(whole_words("…cret123 the plan ghp_ab…"), "…the plan…");
        assert_eq!(whole_words("…oneword…"), "……");
        assert_eq!(whole_words("…tail only"), "…only");
    }

    #[test]
    fn a_folder_holds_only_whole_path_components() {
        assert!(inside("/code/api", "/code/api"));
        assert!(inside("/code/api/crates", "/code/api"));
        assert!(!inside("/code/api-v2", "/code/api"));
        assert!(!inside("/code/api", ""));
    }

    #[test]
    fn limits_are_bounded() {
        assert_eq!(checked_limit(None, MAX_LIMIT).unwrap(), DEFAULT_LIMIT);
        assert!(checked_limit(Some(0), MAX_LIMIT).is_err());
        assert!(checked_limit(Some(MAX_LIMIT + 1), MAX_LIMIT).is_err());
    }
}
