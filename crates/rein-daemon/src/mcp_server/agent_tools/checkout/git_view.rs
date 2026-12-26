//! `checkout_status`, `checkout_worktrees` and `checkout_branches`: git as it
//! is on disk now, read in the folder the thread is recorded in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{ThreadFilter, ThreadId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AgentToolsProvider, explain, parse, structured};
use crate::worktrees::git::{self, Head};

pub(super) const MAX_BRANCHES: usize = 200;
pub(super) const DEFAULT_BRANCHES: usize = 50;
/// The most worktrees one call lists.
const MAX_WORKTREES: usize = 200;
/// The most threads named beside one worktree.
const MAX_THREADS: usize = 20;
const GIT_LIMIT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetArgs {
    thread_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[default]
    Local,
    Remote,
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchArgs {
    thread_id: Option<String>,
    #[serde(default)]
    kind: Kind,
    query: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

/// What git says about one checkout.
#[derive(Debug, Default, PartialEq, Eq)]
struct Checkout {
    top: PathBuf,
    /// The project's main checkout, when git can name it.
    main: Option<PathBuf>,
    linked: bool,
    branch: Option<String>,
    commit: Option<String>,
    /// Files with uncommitted changes; `None` when git gave no answer.
    changed: Option<usize>,
    upstream: Option<Upstream>,
}

#[derive(Debug, PartialEq, Eq)]
struct Upstream {
    name: String,
    ahead: u64,
    behind: u64,
}

/// One branch of a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Branch {
    name: String,
    remote: bool,
    commit: String,
    committed_at: String,
    upstream: Option<String>,
}

/// Reads the checkout `workspace` is in; `None` outside a repository.
fn read_checkout(workspace: &Path) -> Option<Checkout> {
    let top = git::toplevel(workspace)?;
    let ask = |args: &[&str]| {
        git::run_with_timeout(&top, args, GIT_LIMIT)
            .ok()
            .filter(|answer| !answer.is_empty())
    };
    let upstream = ask(&[
        "rev-parse",
        "--abbrev-ref",
        "--symbolic-full-name",
        "@{upstream}",
    ])
    .and_then(|name| {
        let counts = ask(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])?;
        let (ahead, behind) = counts.split_once(char::is_whitespace)?;
        Some(Upstream {
            name,
            ahead: ahead.trim().parse().ok()?,
            behind: behind.trim().parse().ok()?,
        })
    });
    Some(Checkout {
        main: git::repo_of(&top),
        linked: git::is_linked_worktree(&top),
        branch: ask(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
        commit: ask(&["rev-parse", "--verify", "--quiet", "HEAD"]),
        changed: git::status(&top, GIT_LIMIT)
            .ok()
            .map(|status| status.lines().count()),
        upstream,
        top,
    })
}

/// Every branch of the repository at `workspace`, newest commit first.
fn read_branches(workspace: &Path, kind: Kind) -> Result<Vec<Branch>, String> {
    // Neither a ref name nor these other fields can hold a tab.
    let mut args = vec![
        "for-each-ref",
        "--sort=-committerdate",
        "--format=%(refname)%09%(objectname:short)%09%(committerdate:iso-strict)%09%(upstream:short)%09%(symref)",
    ];
    if kind != Kind::Remote {
        args.push("refs/heads/");
    }
    if kind != Kind::Local {
        args.push("refs/remotes/");
    }
    let listed = git::run_bytes_with_timeout(workspace, args, GIT_LIMIT)?;
    Ok(String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(parse_branch)
        .collect())
}

/// One `for-each-ref` line. A symbolic ref (`origin/HEAD`) only repeats the
/// branch it names, so it is left out.
fn parse_branch(line: &str) -> Option<Branch> {
    let mut fields = line.split('\t');
    let full = fields.next()?;
    let commit = fields.next()?.to_owned();
    let committed_at = fields.next()?.to_owned();
    let upstream = fields.next()?;
    if fields.next().is_some_and(|symref| !symref.is_empty()) {
        return None;
    }
    let (name, remote) = match full.strip_prefix("refs/heads/") {
        Some(name) => (name, false),
        None => (full.strip_prefix("refs/remotes/")?, true),
    };
    Some(Branch {
        name: name.to_owned(),
        remote,
        commit,
        committed_at,
        upstream: (!upstream.is_empty()).then(|| upstream.to_owned()),
    })
}

/// The worktree each thread runs in: the deepest one that holds its folder,
/// since a worktree can sit inside the main checkout.
fn threads_by_worktree(
    worktrees: &[PathBuf],
    threads: Vec<(ThreadId, PathBuf)>,
) -> HashMap<PathBuf, Vec<ThreadId>> {
    let mut found: HashMap<PathBuf, Vec<ThreadId>> = HashMap::new();
    for (thread_id, folder) in threads {
        if let Some(holder) = worktrees
            .iter()
            .filter(|path| folder.starts_with(path))
            .max_by_key(|path| path.components().count())
        {
            found.entry(holder.clone()).or_default().push(thread_id);
        }
    }
    found
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ToolError::tool("reading the checkout did not finish"))
}

fn not_git(folder: &str) -> ToolError {
    ToolError::tool(format!("{folder} is not in a git repository"))
}

impl AgentToolsProvider {
    pub(super) async fn checkout_status(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: TargetArgs = parse(args)?;
        let target = self
            .checkout_target(scope, caller, args.thread_id.as_deref())
            .await?;
        let summary = self.checkout_summary(&target).await?;
        let folder = summary.workspace_path.clone();
        let checkout = blocking({
            let folder = PathBuf::from(&folder);
            move || read_checkout(&folder)
        })
        .await?;
        let mut answer = json!({
            "thread_id": target,
            "workspace_path": folder,
            "git": checkout.is_some(),
        });
        if let Some(state) = self.checkouts.get(&target) {
            answer["worktree_move"] = state.json();
        }
        if let Some(attempt) = &summary.computer_move {
            answer["computer_move"] = json!(attempt);
        }
        let Some(checkout) = checkout else {
            return Ok(structured(
                format!("{target} works in {folder}, which is not in a git repository."),
                answer,
            ));
        };
        // The calling turn is running by definition, and a move waits for it.
        let own_turn = summary
            .active_turn_id
            .as_ref()
            .filter(|_| &target == caller);
        let blocked = self
            .manager
            .check_relocation(&target, own_turn)
            .await
            .err()
            .map(explain);
        let branch = match (&checkout.branch, &checkout.commit) {
            (Some(branch), _) => format!("branch {branch}"),
            (None, Some(commit)) => format!("detached at {}", short(commit)),
            (None, None) => "no commit yet".to_owned(),
        };
        let changed = match checkout.changed {
            Some(0) => "no uncommitted changes".to_owned(),
            Some(1) => "1 file with uncommitted changes".to_owned(),
            Some(count) => format!("{count} files with uncommitted changes"),
            None => "git did not report uncommitted changes in time".to_owned(),
        };
        let place = if checkout.linked {
            "a separate worktree"
        } else {
            "the main checkout"
        };
        answer["checkout_root"] = json!(shown(&checkout.top));
        answer["main_checkout"] = json!(checkout.main.as_deref().map(shown));
        answer["is_worktree"] = json!(checkout.linked);
        answer["branch"] = json!(checkout.branch);
        answer["commit"] = json!(checkout.commit);
        answer["changed_files"] = json!(checkout.changed);
        answer["upstream"] = checkout.upstream.as_ref().map_or(
            Value::Null,
            |upstream| json!({"name": upstream.name, "ahead": upstream.ahead, "behind": upstream.behind}),
        );
        answer["can_move_to_worktree"] = json!(blocked.is_none());
        answer["move_blocked_by"] = json!(blocked);
        Ok(structured(
            format!("{target} works in {folder}: {place}, {branch}, {changed}."),
            answer,
        ))
    }

    pub(super) async fn checkout_worktrees(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: TargetArgs = parse(args)?;
        let target = self
            .checkout_target(scope, caller, args.thread_id.as_deref())
            .await?;
        let folder = self.checkout_summary(&target).await?.workspace_path;
        // Only threads this session may reach are named.
        let mut threads = Vec::new();
        for summary in self
            .manager
            .list_threads(&ThreadFilter {
                include_snoozed: true,
                ..ThreadFilter::default()
            })
            .await
        {
            if self
                .authorized_target(scope, &summary.thread_id)
                .await
                .is_ok()
            {
                threads.push((summary.thread_id, summary.workspace_path));
            }
        }
        let read = blocking({
            let folder = PathBuf::from(&folder);
            move || {
                let top = git::toplevel(&folder)?;
                let main = git::repo_of(&top);
                let snapshot = git::registrations(&top);
                let paths: Vec<PathBuf> = snapshot
                    .iter()
                    .flat_map(|snapshot| snapshot.registrations.iter())
                    .filter(|registration| !registration.bare)
                    .map(|registration| registration.path.clone())
                    .collect();
                let threads = threads
                    .into_iter()
                    .map(|(id, path)| (id, git::norm(Path::new(&path))))
                    .collect();
                Some((top, main, snapshot, threads_by_worktree(&paths, threads)))
            }
        })
        .await?;
        let Some((top, main, snapshot, threads)) = read else {
            return Err(not_git(&folder));
        };
        let snapshot = snapshot.map_err(|error| {
            ToolError::tool(format!("git could not list the worktrees: {error}"))
        })?;
        let total = snapshot.registrations.len();
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        for registration in snapshot.registrations.iter().take(MAX_WORKTREES) {
            let current = registration.path == top;
            let is_main = main.as_ref() == Some(&registration.path);
            let running = threads
                .get(&registration.path)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let (branch, commit) = match &registration.head {
                Head::Branch(branch) => (Some(branch.as_str()), None),
                Head::Detached(commit) => (None, Some(commit.as_str())),
                Head::Unknown => (None, None),
            };
            let on = match (registration.bare, branch, commit) {
                (true, ..) => "bare repository".to_owned(),
                (_, Some(branch), _) => branch.to_owned(),
                (_, _, Some(commit)) => format!("detached at {}", short(commit)),
                _ => "branch unknown".to_owned(),
            };
            let mark = if current { " (this thread)" } else { "" };
            lines.push(format!("{} — {on}{mark}", registration.path.display()));
            rows.push(json!({
                "path": shown(&registration.path),
                "branch": branch,
                "detached_commit": commit,
                "main": is_main,
                "current": current,
                "locked": registration.locked,
                "missing": registration.prunable,
                "threads": running.iter().take(MAX_THREADS).collect::<Vec<_>>(),
                "thread_count": running.len(),
            }));
        }
        if !snapshot.complete {
            lines.push("Git could not read every worktree, so this list may miss one.".to_owned());
        }
        Ok(structured(
            lines.join("\n"),
            json!({"worktrees": rows, "total": total, "complete": snapshot.complete}),
        ))
    }

    pub(super) async fn checkout_branches(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: BranchArgs = parse(args)?;
        let limit = args.limit.unwrap_or(DEFAULT_BRANCHES);
        if !(1..=MAX_BRANCHES).contains(&limit) {
            return Err(ToolError::invalid(format!(
                "limit must be 1 to {MAX_BRANCHES}"
            )));
        }
        let target = self
            .checkout_target(scope, caller, args.thread_id.as_deref())
            .await?;
        let folder = self.checkout_summary(&target).await?.workspace_path;
        let kind = args.kind;
        let read = blocking({
            let folder = PathBuf::from(&folder);
            move || {
                let top = git::toplevel(&folder)?;
                let places: HashMap<String, PathBuf> = git::registrations(&top)
                    .map(|snapshot| {
                        snapshot
                            .iter()
                            .filter(|registration| !registration.bare)
                            .filter_map(|registration| {
                                Some((registration.branch()?.to_owned(), registration.path.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some((read_branches(&top, kind), places, top))
            }
        })
        .await?;
        let Some((branches, places, top)) = read else {
            return Err(not_git(&folder));
        };
        let mut branches = branches.map_err(|error| {
            ToolError::tool(format!("git could not list the branches: {error}"))
        })?;
        if let Some(query) = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            let query = query.to_lowercase();
            branches.retain(|branch| branch.name.to_lowercase().contains(&query));
        }
        let total = branches.len();
        let rows: Vec<Value> = branches
            .iter()
            .skip(args.offset)
            .take(limit)
            .map(|branch| {
                // A remote branch is never checked out itself.
                let place = places.get(&branch.name).filter(|_| !branch.remote);
                json!({
                    "name": branch.name,
                    "remote": branch.remote,
                    "commit": branch.commit,
                    "committed_at": branch.committed_at,
                    "upstream": branch.upstream,
                    "checked_out_at": place.map(|path| shown(path)),
                    "current": place == Some(&top),
                })
            })
            .collect();
        let next = args.offset.saturating_add(rows.len());
        let lines: Vec<String> = rows
            .iter()
            .map(|row| {
                let name = row["name"].as_str().unwrap_or_default();
                match row["checked_out_at"].as_str() {
                    Some(place) => format!("{name} — in {place}"),
                    None => name.to_owned(),
                }
            })
            .collect();
        Ok(structured(
            if lines.is_empty() {
                "No branches match.".to_owned()
            } else {
                lines.join("\n")
            },
            json!({
                "branches": rows,
                "total": total,
                "next_offset": (next < total).then_some(next),
            }),
        ))
    }
}

/// A path as text; one that is not valid UTF-8 is shown as near as it can be.
fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_line_is_read_and_a_symbolic_ref_is_left_out() {
        let local = parse_branch(
            "refs/heads/feature/a\tabc123\t2026-12-01T10:00:00+00:00\torigin/feature/a\t",
        )
        .unwrap();
        assert_eq!(local.name, "feature/a");
        assert!(!local.remote);
        assert_eq!(local.upstream.as_deref(), Some("origin/feature/a"));
        let remote =
            parse_branch("refs/remotes/origin/main\tabc123\t2026-12-01T10:00:00+00:00\t\t")
                .unwrap();
        assert_eq!((remote.name.as_str(), remote.remote), ("origin/main", true));
        assert_eq!(remote.upstream, None);
        assert_eq!(
            parse_branch(
                "refs/remotes/origin/HEAD\tabc123\t2026-12-01T10:00:00+00:00\t\trefs/remotes/origin/main"
            ),
            None
        );
        assert_eq!(parse_branch("refs/heads/cut"), None);
    }

    #[test]
    fn a_thread_belongs_to_the_deepest_worktree_that_holds_it() {
        let worktrees = [
            PathBuf::from("/code/api"),
            PathBuf::from("/code/api/.worktrees/fix"),
        ];
        let threads = [
            ("root", "/code/api/crates"),
            ("nested", "/code/api/.worktrees/fix"),
            ("sibling", "/code/api-two"),
        ]
        .map(|(id, path)| (ThreadId::new(id), PathBuf::from(path)))
        .to_vec();
        let found = threads_by_worktree(&worktrees, threads);
        assert_eq!(found[&worktrees[0]], [ThreadId::new("root")]);
        assert_eq!(found[&worktrees[1]], [ThreadId::new("nested")]);
        assert_eq!(found.len(), 2);
    }
}
