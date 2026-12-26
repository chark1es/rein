//! `threads_launch` and `threads_launch_many`.
//!
//! A launch runs in its own task: making a worktree can outlast the harness's
//! limit on one tool call, and a create cut off halfway would leave the agent
//! guessing whether its thread exists. A call that runs out of time answers
//! with the launch ids, which `threads_list` shows on the threads.

use std::sync::Arc;
use std::time::Duration;

use rein_mcp::provider::ToolError;
use rein_mcp::types::CallToolResult;
use rein_protocol::{HarnessKind, RuntimeMode, ThreadId, ThreadSummary, WorktreeRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AgentToolsProvider, structured};
use super::{LAUNCH_PREFIX, manager_error, parse_args, parse_harness};
use crate::thread_starts::START_ID_MAX_LEN;
use crate::threads::agent_delivery::{Written, attribution};
use crate::threads::{CreatedThread, NewThread, ThreadManager};

/// The most threads one call starts.
pub(super) const MAX_THREADS: usize = 8;
const MAX_PROMPT_CHARS: usize = 100_000;
/// How long a call waits for its threads: under the 60 seconds after which
/// the strictest harness gives up on a tool call.
const ANSWER_WITHIN: Duration = Duration::from_secs(45);

/// What one new thread runs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadArgs {
    prompt: String,
    harness: Option<String>,
    agent_id: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    fast: Option<bool>,
    runtime_mode: Option<RuntimeMode>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Workspace {
    #[default]
    Project,
    Worktree,
    Scratch,
}

/// Where new threads run.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceArgs {
    project: Option<String>,
    machine: Option<String>,
    #[serde(default)]
    workspace: Workspace,
    branch: Option<String>,
    #[serde(default)]
    start_from_origin: bool,
}

/// The keys of [`PlaceArgs`], which a call gives beside its thread's.
const PLACE_KEYS: &[&str] = &[
    "project",
    "machine",
    "workspace",
    "branch",
    "start_from_origin",
];

/// The schema of one thread to start.
pub(super) fn thread_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {"type": "string", "minLength": 1, "description": "The whole task. The new thread sees nothing of this conversation."},
            "harness": {"type": "string", "enum": ["claude-code", "codex", "opencode", "antigravity", "acp"]},
            "agent_id": {"type": "string", "description": "Configured ACP agent, when harness is acp."},
            "model": {"type": "string", "description": "Required when harness is not this thread's."},
            "reasoning_effort": {"type": "string"},
            "fast": {"type": "boolean"},
            "runtime_mode": {"type": "string", "enum": ["approval_required", "auto_accept_edits", "plan", "full_access"]}
        },
        "required": ["prompt"],
        "additionalProperties": false
    })
}

/// Takes the place arguments out of a call's own.
fn split_place(args: &Value) -> Result<(PlaceArgs, Value), ToolError> {
    let mut rest = args.clone();
    let mut place = serde_json::Map::new();
    if let Some(fields) = rest.as_object_mut() {
        for key in PLACE_KEYS {
            if let Some(value) = fields.remove(*key) {
                place.insert((*key).to_owned(), value);
            }
        }
    }
    Ok((parse_args(&Value::Object(place))?, rest))
}

/// The start id of one launch: the mark, the thread that asked, and a new id.
fn launch_id(caller: &ThreadId) -> String {
    let unique = ThreadId::new_uuid_v7();
    let id = format!("{LAUNCH_PREFIX}{caller}:{unique}");
    if crate::thread_starts::valid_start_id(&id) {
        id
    } else {
        // An imported thread's id can be longer than a start id allows.
        debug_assert!(LAUNCH_PREFIX.len() + unique.as_str().len() <= START_ID_MAX_LEN);
        format!("{LAUNCH_PREFIX}{unique}")
    }
}

fn blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A new thread's request. Whatever the call leaves out is the caller's, and
/// its permission is never above the caller's. Its prompt says that the
/// caller's agent wrote it; `title` is the caller's, already redacted.
fn new_thread(
    caller: &ThreadSummary,
    title: &str,
    args: ThreadArgs,
) -> Result<NewThread, ToolError> {
    let prompt = args.prompt.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(ToolError::invalid(format!(
            "prompt must be 1 to {MAX_PROMPT_CHARS} characters"
        )));
    }
    let harness = match blank(args.harness) {
        Some(name) => parse_harness(&name)?,
        None => caller.harness,
    };
    let agent_id = blank(args.agent_id);
    // Settings carry over only to the same agent: a model or an effort of one
    // harness means nothing to another.
    let same_agent = harness == caller.harness
        && (harness != HarnessKind::Acp || agent_id.is_none() || agent_id == caller.agent_id);
    let named_model = blank(args.model);
    let same_model = same_agent
        && named_model
            .as_ref()
            .is_none_or(|model| model == &caller.model);
    let model = match named_model {
        Some(model) => model,
        None if same_agent => caller.model.clone(),
        None => {
            return Err(ToolError::invalid(format!(
                "model is required for {}: this thread runs another agent",
                harness.slug()
            )));
        }
    };
    Ok(NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: caller.host.clone(),
        harness,
        agent_id: agent_id.or_else(|| caller.agent_id.clone().filter(|_| same_agent)),
        workspace_path: String::new(),
        model,
        prompt: format!(
            "{}\n\n{prompt}",
            attribution(Written::Message, &caller.thread_id, title)
        ),
        attachments: Vec::new(),
        runtime_mode: args
            .runtime_mode
            .unwrap_or(caller.runtime_mode)
            .clamped_to(caller.runtime_mode),
        reasoning_effort: blank(args.reasoning_effort)
            .or_else(|| caller.reasoning_effort.clone().filter(|_| same_model)),
        fast: args.fast.unwrap_or(same_model && caller.fast),
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: Some(launch_id(&caller.thread_id)),
    })
}

/// Puts the requests where the call asked. A shared worktree is made by the
/// first; [`start_all`] points the rest at it.
fn place(
    requests: &mut [NewThread],
    args: &PlaceArgs,
    folder: Option<&str>,
) -> Result<(), ToolError> {
    let branch = blank(args.branch.clone());
    if args.workspace != Workspace::Worktree && (branch.is_some() || args.start_from_origin) {
        return Err(ToolError::invalid(
            "branch and start_from_origin need workspace worktree",
        ));
    }
    if args.workspace == Workspace::Scratch {
        if args.project.is_some() {
            return Err(ToolError::invalid(
                "a scratch folder has no project; leave project out",
            ));
        }
        for request in requests {
            request.chat = true;
        }
        return Ok(());
    }
    let folder = folder.ok_or_else(|| ToolError::invalid("pass a project"))?;
    for request in requests.iter_mut() {
        request.workspace_path = folder.to_owned();
    }
    if args.workspace == Workspace::Worktree
        && let Some(first) = requests.first_mut()
    {
        first.worktree = Some(match branch {
            Some(branch) => WorktreeRequest::Named(branch),
            None => WorktreeRequest::Generated(true),
        });
        first.start_from_origin = args.start_from_origin;
    }
    Ok(())
}

/// Starts the threads in order. When the first makes a worktree the others
/// run in it, so without it none of them starts.
async fn start_all(
    manager: Arc<ThreadManager>,
    requests: Vec<NewThread>,
    fs: Option<Arc<crate::fs::FsService>>,
    worktrees: Option<Arc<crate::worktrees::WorktreeTracker>>,
) -> Vec<Result<CreatedThread, String>> {
    let shares_worktree = requests
        .first()
        .is_some_and(|request| request.worktree.is_some());
    let mut shared: Option<String> = None;
    let mut outcomes = Vec::with_capacity(requests.len());
    for (index, mut request) in requests.into_iter().enumerate() {
        if shares_worktree && index > 0 {
            let Some(folder) = &shared else {
                outcomes.push(Err("not started: the worktree was not made".to_owned()));
                continue;
            };
            request.workspace_path.clone_from(folder);
        }
        let outcome = manager
            .create_thread(request)
            .await
            .map_err(|error| manager_error(error).message);
        // Register even when the MCP request timed out while Git was busy.
        if let Ok(created) = &outcome {
            let path = &created.summary.workspace_path;
            if let Some(fs) = &fs
                && let Err(error) = fs.allow_root(path)
            {
                tracing::warn!(%path, %error, "IDE root not authorised");
            }
            if index == 0 {
                shared = Some(path.clone());
                if shares_worktree && let Some(tracker) = &worktrees {
                    tracker
                        .register_thread_worktree(&created.thread_id, path)
                        .await;
                }
            }
        }
        outcomes.push(outcome);
    }
    outcomes
}

impl AgentToolsProvider {
    pub(super) async fn threads_launch(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let (place, thread) = split_place(args)?;
        let thread: ThreadArgs = parse_args(&thread)?;
        self.launch(caller, place, vec![thread]).await
    }

    pub(super) async fn threads_launch_many(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ManyArgs {
            threads: Vec<ThreadArgs>,
        }
        let (place, rest) = split_place(args)?;
        let many: ManyArgs = parse_args(&rest)?;
        if !(1..=MAX_THREADS).contains(&many.threads.len()) {
            return Err(ToolError::invalid(format!(
                "threads must hold 1 to {MAX_THREADS} entries"
            )));
        }
        if place.workspace == Workspace::Scratch {
            return Err(ToolError::invalid(
                "threads_launch_many shares one checkout; start scratch threads with threads_launch",
            ));
        }
        self.launch(caller, place, many.threads).await
    }

    async fn launch(
        &self,
        caller: &ThreadId,
        place_args: PlaceArgs,
        threads: Vec<ThreadArgs>,
    ) -> Result<CallToolResult, ToolError> {
        self.check_machine(place_args.machine.as_deref())?;
        let caller = self.summary_of(caller).await?;
        // A folder is a registered project's or this thread's own, never a
        // path the model made up.
        let folder = match blank(place_args.project.clone()) {
            Some(wanted) => self.project_named(&wanted).await?.path,
            None => caller.workspace_path.clone(),
        };
        let title = self.redactor.title(&caller.title);
        // Every request is checked before the first thread starts.
        let mut requests = threads
            .into_iter()
            .map(|thread| new_thread(&caller, &title, thread))
            .collect::<Result<Vec<_>, _>>()?;
        place(&mut requests, &place_args, Some(&folder))?;
        let launch_ids: Vec<String> = requests
            .iter()
            .filter_map(|request| request.start_id.clone())
            .collect();

        let work = tokio::spawn(start_all(
            Arc::clone(&self.manager),
            requests,
            self.fs.clone(),
            self.worktrees.clone(),
        ));
        let outcomes = match tokio::time::timeout(ANSWER_WITHIN, work).await {
            Ok(Ok(outcomes)) => outcomes,
            Ok(Err(_)) => {
                return Err(ToolError::tool(
                    "the launch stopped before it finished; threads_list shows what started",
                ));
            }
            Err(_) => {
                return Ok(structured(
                    "Still starting. Do not launch again: threads_list shows each thread with its launch_id once it exists.",
                    json!({"started": [], "pending_launch_ids": launch_ids}),
                ));
            }
        };
        let total = outcomes.len();
        let mut started = Vec::new();
        let mut failed = Vec::new();
        let mut lines = Vec::new();
        for (index, outcome) in outcomes.into_iter().enumerate() {
            match outcome {
                Ok(created) => {
                    lines.push(format!("Started {}", self.line(&created.summary)));
                    let mut row = self.brief(&created.summary);
                    row["turn_id"] = json!(created.turn_id);
                    started.push(row);
                }
                Err(message) => {
                    lines.push(format!("Thread {} did not start: {message}", index + 1));
                    failed.push(json!({"index": index, "error": message}));
                }
            }
        }
        let mut result = structured(
            lines.join("\n"),
            json!({"started": started, "failed": failed}),
        );
        result.is_error = failed.len() == total;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests(count: usize) -> Vec<NewThread> {
        (0..count)
            .map(|index| NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: rein_protocol::HostId::new("host_test"),
                harness: HarnessKind::Codex,
                agent_id: None,
                workspace_path: String::new(),
                model: "default".into(),
                prompt: format!("task {index}"),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .collect()
    }

    fn at(workspace: Workspace) -> PlaceArgs {
        PlaceArgs {
            workspace,
            ..PlaceArgs::default()
        }
    }

    #[test]
    fn a_call_is_split_into_its_place_and_its_thread() {
        let (place, thread) = split_place(&json!({
            "prompt": "go",
            "project": "api",
            "workspace": "worktree",
            "branch": "fix",
        }))
        .unwrap();
        assert_eq!(place.workspace, Workspace::Worktree);
        assert_eq!(place.project.as_deref(), Some("api"));
        assert_eq!(thread, json!({"prompt": "go"}));
        assert!(split_place(&json!({"workspace": "elsewhere"})).is_err());
        assert!(
            parse_args::<ThreadArgs>(&json!({"prompt": "go", "workspace_path": "/etc"})).is_err()
        );
    }

    #[test]
    fn only_the_first_thread_makes_the_shared_worktree() {
        let mut requests = requests(3);
        let args = PlaceArgs {
            branch: Some("fix".into()),
            start_from_origin: true,
            ..at(Workspace::Worktree)
        };
        place(&mut requests, &args, Some("/code/api")).unwrap();
        assert_eq!(
            requests[0].worktree,
            Some(WorktreeRequest::Named("fix".into()))
        );
        assert!(requests[0].start_from_origin);
        assert!(
            requests[1..]
                .iter()
                .all(|request| request.worktree.is_none() && !request.start_from_origin)
        );
        assert!(
            requests
                .iter()
                .all(|request| request.workspace_path == "/code/api")
        );
    }

    #[test]
    fn a_scratch_thread_has_no_project_and_no_branch() {
        let mut one = requests(1);
        place(&mut one, &at(Workspace::Scratch), None).unwrap();
        assert!(one[0].chat);
        assert!(one[0].workspace_path.is_empty());
        let with_project = PlaceArgs {
            project: Some("api".into()),
            ..at(Workspace::Scratch)
        };
        assert!(place(&mut requests(1), &with_project, None).is_err());
        for workspace in [Workspace::Scratch, Workspace::Project] {
            let with_branch = PlaceArgs {
                branch: Some("fix".into()),
                ..at(workspace)
            };
            assert!(place(&mut requests(1), &with_branch, Some("/code/api")).is_err());
        }
    }

    #[test]
    fn a_launch_id_is_marked_unique_and_always_valid() {
        let caller = ThreadId::new("th_caller");
        let first = launch_id(&caller);
        assert!(first.starts_with("agent-launch:th_caller:"));
        assert_ne!(first, launch_id(&caller));
        let long = launch_id(&ThreadId::new("x".repeat(200)));
        assert!(long.starts_with(LAUNCH_PREFIX));
        assert!(crate::thread_starts::valid_start_id(&long));
    }
}
