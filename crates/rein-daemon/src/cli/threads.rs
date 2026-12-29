//! `reind thread list|show|start|send|configure|models`.
//!
//! A prompt goes to the provider and model a thread runs on, so starting one
//! takes both by name. Moving a thread to another provider hands that
//! provider the conversation so far; the person agrees to it first.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use rein_harness::models::is_default_placeholder;
use rein_protocol::{
    ClientRequest, HarnessKind, HarnessModelStatus, HostId, MessageRole, ResponseBody, RuntimeMode,
    ThreadFilter, ThreadId, ThreadSummary, TurnId, WorktreeRequest,
};
use serde_json::json;

use super::client::{Client, RequestError, unexpected};
use super::output;
use super::transcript::{self, Body, Transcript};
use crate::config::Config;

/// A start may fetch from a remote and make a worktree first.
const START_WAIT: Duration = Duration::from_secs(10 * 60);

/// The longest prompt read from standard input.
const MAX_PROMPT: u64 = 1024 * 1024;

/// Thread subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum ThreadCommand {
    /// List threads, the one used last first.
    List {
        /// Only threads on this provider.
        #[arg(long, value_name = "PROVIDER", value_parser = parse_provider)]
        provider: Option<HarnessKind>,
        /// Only threads whose title contains this.
        #[arg(long, value_name = "TEXT")]
        search: Option<String>,
        /// List archived threads instead.
        #[arg(long)]
        archived: bool,
        /// Include subagents and side chats.
        #[arg(long)]
        children: bool,
        /// At most this many.
        #[arg(long, value_name = "N", default_value_t = 30)]
        limit: usize,
    },
    /// Print a thread's conversation.
    Show {
        /// The thread id (thr_…).
        thread: String,
        /// How many of its newest turns.
        #[arg(long, value_name = "N", default_value_t = 5,
              value_parser = clap::value_parser!(u32).range(1..=200))]
        turns: u32,
        /// Read the turns before this point, as an earlier `show` named it.
        #[arg(long, value_name = "SEQ", value_parser = clap::value_parser!(u64).range(1..))]
        before: Option<u64>,
        /// Include what each tool was given and answered.
        #[arg(long)]
        tools: bool,
    },
    /// Start a thread. The prompt goes to the provider and model you name.
    Start(StartArgs),
    /// Send a message to a thread. It waits its turn while the agent works.
    Send {
        /// The thread id (thr_…).
        thread: String,
        /// The message, or `-` to read it from standard input.
        prompt: String,
        /// Give it to the agent in the turn it is working on now.
        #[arg(long)]
        steer: bool,
        /// Your own id for this message. Sending it again with the same id
        /// never sends it twice.
        #[arg(long, value_name = "ID")]
        id: Option<String>,
    },
    /// Change the provider, model or settings a thread runs with.
    Configure(ConfigureArgs),
    /// List the models a provider offers here.
    Models {
        /// Only this provider.
        #[arg(value_name = "PROVIDER", value_parser = parse_provider)]
        provider: Option<HarnessKind>,
        /// Ask the providers again. The new list shows on the next call.
        #[arg(long)]
        refresh: bool,
    },
}

/// `reind thread start`.
#[derive(Clone, Debug, Args)]
pub struct StartArgs {
    /// The first message, or `-` to read it from standard input.
    pub prompt: String,
    /// claude-code, codex, opencode, antigravity or acp.
    #[arg(long, value_name = "PROVIDER", value_parser = parse_provider)]
    pub provider: HarnessKind,
    /// The model id; `reind thread models` lists them.
    #[arg(long, value_name = "MODEL")]
    pub model: String,
    /// The configured ACP agent, with `--provider acp`.
    #[arg(long, value_name = "ID")]
    pub agent: Option<String>,
    /// The folder to work in (default: this one).
    #[arg(long, value_name = "PATH")]
    pub project: Option<PathBuf>,
    /// Start a chat in an empty folder of its own, with no project.
    #[arg(long, conflicts_with_all = ["project", "worktree"])]
    pub chat: bool,
    /// Work in a new git worktree, on this branch if you name one.
    #[arg(long, value_name = "BRANCH", num_args = 0..=1, require_equals = true)]
    pub worktree: Option<Option<String>>,
    /// Branch the worktree from the remote's default branch.
    #[arg(long, requires = "worktree")]
    pub from_origin: bool,
    /// approval-required, auto-accept-edits, plan or full-access.
    #[arg(
        long,
        value_name = "MODE",
        default_value = "approval-required",
        value_parser = parse_mode
    )]
    pub mode: RuntimeMode,
    /// The reasoning effort, in the provider's own words.
    #[arg(long, value_name = "EFFORT")]
    pub effort: Option<String>,
    /// Ask for the provider's fast tier.
    #[arg(long)]
    pub fast: bool,
    /// Your own id for this start. Starting again with the same id never
    /// makes a second thread.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,
}

/// `reind thread configure`.
#[derive(Clone, Debug, Args)]
#[command(group = clap::ArgGroup::new("change")
    .required(true)
    .multiple(true)
    .args(["provider", "model", "effort", "fast", "mode"]))]
pub struct ConfigureArgs {
    /// The thread id (thr_…).
    pub thread: String,
    /// Move the thread to this provider. Needs `--model`.
    #[arg(long, value_name = "PROVIDER", value_parser = parse_provider, requires = "model")]
    pub provider: Option<HarnessKind>,
    /// The configured ACP agent, with `--provider acp`.
    #[arg(long, value_name = "ID", requires = "provider")]
    pub agent: Option<String>,
    /// The model for the next turns.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// The reasoning effort, or `default` for the provider's own.
    #[arg(long, value_name = "EFFORT")]
    pub effort: Option<String>,
    /// Use the provider's fast tier.
    #[arg(long, value_name = "on|off", value_parser = super::parse_switch)]
    pub fast: Option<bool>,
    /// approval-required, auto-accept-edits, plan or full-access.
    #[arg(long, value_name = "MODE", value_parser = parse_mode)]
    pub mode: Option<RuntimeMode>,
    /// Agree that another provider receives this conversation, or may when
    /// rein cannot tell which one a Pi model belongs to.
    #[arg(long)]
    pub share_history: bool,
}

pub(super) fn parse_provider(value: &str) -> Result<HarnessKind, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude-code" | "claude" => Ok(HarnessKind::ClaudeCode),
        "codex" => Ok(HarnessKind::Codex),
        "opencode" => Ok(HarnessKind::Opencode),
        "antigravity" => Ok(HarnessKind::Antigravity),
        "acp" => Ok(HarnessKind::Acp),
        _ => Err("expected claude-code, codex, opencode, antigravity or acp".into()),
    }
}

fn parse_mode(value: &str) -> Result<RuntimeMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "approval-required" => Ok(RuntimeMode::ApprovalRequired),
        "auto-accept-edits" => Ok(RuntimeMode::AutoAcceptEdits),
        "plan" => Ok(RuntimeMode::Plan),
        "full-access" => Ok(RuntimeMode::FullAccess),
        _ => Err("expected approval-required, auto-accept-edits, plan or full-access".into()),
    }
}

/// The text of a prompt argument; `-` reads standard input.
fn read_prompt(argument: String) -> Result<String> {
    let text = if argument == "-" {
        let mut text = String::new();
        std::io::stdin()
            .lock()
            .take(MAX_PROMPT + 1)
            .read_to_string(&mut text)
            .context("read the message from standard input")?;
        if text.len() as u64 > MAX_PROMPT {
            bail!("the message is longer than 1 MB");
        }
        text
    } else {
        argument
    };
    if text.trim().is_empty() {
        bail!("the message is empty");
    }
    Ok(text)
}

/// Who a thread's messages go to: `codex (gpt-5)`.
pub(super) fn recipient(harness: HarnessKind, agent: Option<&str>, model: &str) -> String {
    let provider = match agent {
        Some(agent) if harness == HarnessKind::Acp => format!("acp agent {agent}"),
        _ => harness.slug().to_owned(),
    };
    output::line(&format!("{provider} ({model})"), 160)
}

fn summary_recipient(summary: &ThreadSummary) -> String {
    recipient(summary.harness, summary.agent_id.as_deref(), &summary.model)
}

/// ACP threads name an agent, and only they do.
pub(super) fn check_agent(harness: HarnessKind, agent: Option<&str>) -> Result<()> {
    match (harness, agent) {
        (HarnessKind::Acp, None) => {
            bail!("--provider acp needs --agent; Settings lists the ids of your agents")
        }
        (HarnessKind::Acp, Some(_)) | (_, None) => Ok(()),
        (_, Some(_)) => bail!("--agent only goes with --provider acp"),
    }
}

/// What a thread is doing, in a word or two.
fn state(summary: &ThreadSummary) -> String {
    if summary.lifecycle.archived_at.is_some() {
        "archived".into()
    } else if summary.needs_attention {
        "needs you".into()
    } else {
        output::word(&summary.agent_state)
    }
}

fn row(summary: &ThreadSummary) -> String {
    let title = output::line(&summary.title, 80);
    let place = if summary.chat {
        "chat".to_owned()
    } else {
        let path = summary
            .project_path
            .as_deref()
            .unwrap_or(&summary.workspace_path);
        output::line(path, 200)
    };
    format!(
        "{}  {:<12}  {}\n    {} · {} · {}",
        output::line(summary.thread_id.as_str(), 80),
        state(summary),
        if title.is_empty() { "Untitled" } else { &title },
        summary_recipient(summary),
        place,
        output::when(summary.last_activity),
    )
}

/// One conversation as text, oldest first.
fn conversation(transcript: &Transcript, tools: bool) -> String {
    let mut out: Vec<String> = Vec::new();
    for row in &transcript.rows {
        out.push(match &row.body {
            Body::Message {
                role,
                text,
                files,
                partial,
            } => {
                let who = match role {
                    MessageRole::User => "You",
                    MessageRole::Assistant => "Agent",
                    MessageRole::System => "rein",
                };
                let mut message = format!(
                    "{who}{}\n{}",
                    if *partial { " (still writing)" } else { "" },
                    output::indented(text)
                );
                for file in files {
                    message.push_str(&format!("\n    [{}]", output::line(file, 120)));
                }
                message
            }
            Body::Tool { call } => {
                let mut line = format!(
                    "  · {} ({}) {}",
                    output::line(&call.name, 60),
                    output::word(&call.status),
                    output::line(&call.summary, 160)
                );
                if tools {
                    if let Some(input) = &call.input {
                        line.push_str(&format!("\n{}", output::indented(&input.to_string())));
                    }
                    if let Some(answer) = &call.output {
                        line.push_str(&format!("\n{}", output::indented(answer)));
                    }
                }
                line
            }
            Body::Delegated {
                thread_id,
                task,
                harness,
                model,
                state,
            } => format!(
                "  · subagent on {} ({}) {}{}",
                recipient(*harness, None, model),
                output::word(state),
                output::line(task, 160),
                thread_id
                    .as_ref()
                    .map(|id| format!("\n    {}", output::line(id.as_str(), 80)))
                    .unwrap_or_default()
            ),
            Body::Waiting { prompt } => {
                format!("Waiting for you\n{}", output::indented(prompt))
            }
            Body::SystemNotice { message } => format!("Notice\n{}", output::indented(message)),
            Body::Error { message } => format!("Error\n{}", output::indented(message)),
            Body::Switched { from, to } => {
                format!("— Switched from {} to {} —", from.slug(), to.slug())
            }
        });
    }
    out.join("\n\n")
}

/// Turns an answer that never came into words that say how to find out.
fn retry_hint(error: RequestError, what: &str, id: Option<&str>) -> anyhow::Error {
    match (error, id) {
        (RequestError::Lost(reason), Some(id)) => anyhow::anyhow!(
            "{reason}. {what} may still have gone through. Run the same command with --id {id} to find out; it is never done twice."
        ),
        (error, _) => error.into(),
    }
}

/// A thread to start.
pub(super) struct NewThread {
    pub(super) harness: HarnessKind,
    pub(super) agent: Option<String>,
    pub(super) model: String,
    pub(super) prompt: String,
    /// The folder to work in, or `None` for a chat.
    pub(super) folder: Option<String>,
    pub(super) mode: RuntimeMode,
    pub(super) effort: Option<String>,
    pub(super) fast: bool,
    pub(super) worktree: Option<WorktreeRequest>,
    pub(super) from_origin: bool,
    pub(super) id: Option<String>,
}

/// The request that starts `new`, and the id it is known by: the person's own,
/// else a new one. The daemon runs one start per id and answers every other
/// request with that id with the thread the first one made.
pub(super) fn start_request(host: HostId, new: NewThread) -> (String, ClientRequest) {
    let id = new.id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let request = ClientRequest::CreateThread {
        host,
        harness: new.harness,
        agent_id: new.agent,
        chat: new.folder.is_none(),
        workspace_path: new.folder.unwrap_or_default(),
        model: new.model,
        prompt: new.prompt,
        attachments: Vec::new(),
        runtime_mode: new.mode,
        reasoning_effort: new.effort,
        fast: new.fast,
        worktree: new.worktree,
        start_from_origin: new.from_origin,
        start_id: Some(id.clone()),
        group: None,
    };
    (id, request)
}

/// Starts a thread, at most once for its id.
pub(super) async fn create(
    client: &mut Client,
    new: NewThread,
) -> Result<(ThreadId, TurnId, ThreadSummary)> {
    let (id, request) = start_request(client.host.clone(), new);
    let answer = client
        .request_within(request, START_WAIT)
        .await
        .map_err(|error| retry_hint(error, "The start", Some(&id)))?;
    match answer {
        ResponseBody::ThreadCreated {
            thread_id,
            turn_id,
            summary,
        } => Ok((thread_id, turn_id, summary)),
        _ => Err(unexpected()),
    }
}

/// An existing folder as the daemon stores it: absolute, without links.
pub(super) fn folder(path: &std::path::Path) -> Result<String> {
    let folder = std::fs::canonicalize(path)
        .map(crate::service::strip_verbatim_prefix)
        .with_context(|| format!("open the folder {}", path.display()))?;
    if !folder.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    folder
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("the folder's path is not valid Unicode"))
}

/// A thread's current summary.
async fn summary(client: &mut Client, thread_id: &ThreadId) -> Result<ThreadSummary> {
    let answer = client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: true,
            tail_turns: Some(1),
            before_seq: None,
        })
        .await?;
    match answer {
        ResponseBody::Thread { summary, .. } => Ok(summary),
        _ => Err(unexpected()),
    }
}

/// Whether the next turn goes to another company than the last one did.
/// OpenCode names it in the model id (`anthropic/…`), so a new model there
/// can be a new recipient too.
fn changes_recipient(
    now: &ThreadSummary,
    harness: HarnessKind,
    agent: Option<&str>,
    model: &str,
) -> bool {
    if now.harness != harness {
        return true;
    }
    match harness {
        HarnessKind::Acp => now.agent_id.as_deref() != agent,
        HarnessKind::Opencode => {
            now.model.split_once('/').map(|(vendor, _)| vendor)
                != model.split_once('/').map(|(vendor, _)| vendor)
        }
        _ => false,
    }
}

/// What a new model does to who receives the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    /// The same provider as now.
    Stays,
    /// Another provider.
    Moves,
    /// rein cannot tell, so the person is asked as if it were another.
    Unclear,
}

/// The `provider/id` that Pi runs for `wanted`, chosen as Pi's adapter does:
/// that exact name, else a bare id only one provider offers. `None` when the
/// list does not settle it, and for Pi's own default.
fn pi_model<'a>(models: &'a [String], wanted: &str) -> Option<&'a str> {
    let wanted = wanted.trim();
    if is_default_placeholder(wanted) {
        return None;
    }
    if let Some(exact) = models.iter().find(|model| *model == wanted) {
        return Some(exact);
    }
    let mut same = models
        .iter()
        .filter(|model| model.split_once('/').is_some_and(|(_, id)| id == wanted));
    same.next()
        .filter(|_| same.next().is_none())
        .map(String::as_str)
}

/// The provider in a `provider/id`.
fn model_provider(model: &str) -> Option<&str> {
    model
        .split_once('/')
        .map(|(provider, _)| provider)
        .filter(|provider| !provider.is_empty())
}

/// Custom ACP agents can route a model to another provider without
/// changing the agent id. Namespaces are a hint, not an ACP guarantee.
fn acp_move(now: &ThreadSummary, wanted: &str) -> Move {
    let previous = now
        .reported_model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
        .unwrap_or(&now.model);
    if model_provider(previous.trim()) == model_provider(wanted.trim()) {
        Move::Stays
    } else {
        Move::Unclear
    }
}

/// Whether `wanted` takes a Pi thread to another model provider. `models` is
/// what Pi listed, as `provider/id`.
fn pi_move(now: &ThreadSummary, wanted: &str, models: &[String]) -> Move {
    let wanted = wanted.trim();
    let unchanged = if is_default_placeholder(wanted) {
        is_default_placeholder(&now.model)
    } else {
        now.reported_model.is_none() && wanted == now.model.trim()
    };
    if unchanged {
        return Move::Stays;
    }
    // What the session said it runs beats what was asked for. Pi always
    // reports a full `provider/id`.
    let from = match now.reported_model.as_deref() {
        Some(reported) => model_provider(reported),
        None => pi_model(models, &now.model).and_then(model_provider),
    };
    match (from, pi_model(models, wanted).and_then(model_provider)) {
        (Some(from), Some(to)) if from == to => Move::Stays,
        (Some(_), Some(_)) => Move::Moves,
        _ => Move::Unclear,
    }
}

/// The models a configured agent listed as `provider/id`, when it runs Pi;
/// `None` for any other agent. An agent that cannot be read may be Pi, and a
/// list that is not ready settles nothing: both come back empty, which leaves
/// every new model [`Move::Unclear`].
async fn pi_models(client: &mut Client, agent: &str) -> Result<Option<Vec<String>>> {
    // Only the full configuration has the arguments that make a command Pi. It
    // can hold credentials, so it is dropped here and never printed.
    match client
        .request(ClientRequest::GetAcpAgent {
            id: agent.to_owned(),
        })
        .await
    {
        Ok(ResponseBody::AcpAgentSpec { agent }) => {
            let pi = rein_harness::acp_providers::provider_for(&agent)
                .is_some_and(|provider| matches!(provider.id, "pi" | "pi-acp"));
            if !pi {
                return Ok(None);
            }
        }
        Ok(_) => return Err(unexpected()),
        Err(RequestError::Refused(_)) => return Ok(Some(Vec::new())),
        Err(error) => return Err(error.into()),
    }
    let answer = client
        .request(ClientRequest::ListHarnessModels {
            host: None,
            refresh: false,
            harness: Some(HarnessKind::Acp),
            agent_id: Some(agent.to_owned()),
        })
        .await?;
    let ResponseBody::HarnessModels { catalogs, .. } = answer else {
        return Err(unexpected());
    };
    Ok(Some(
        catalogs
            .into_iter()
            .filter(|catalog| {
                catalog.agent_id.as_deref() == Some(agent)
                    && catalog.status == HarnessModelStatus::Ready
            })
            .flat_map(|catalog| catalog.models)
            .map(|model| model.id)
            .collect(),
    ))
}

/// What the person agrees to before `change`, or `None` when nobody new
/// receives the conversation.
fn sharing(change: Move, from: &str, to: &str) -> Option<String> {
    match change {
        Move::Stays => None,
        Move::Moves => Some(format!(
            "This thread moves from {from} to {to}. Its next message also sends that provider the conversation so far."
        )),
        Move::Unclear => Some(format!(
            "This thread moves from {from} to {to}. rein cannot tell whether both go to the same model provider, so its next message may send another one the conversation so far."
        )),
    }
}

/// What to tell the person about a message the daemon accepted.
fn accepted(to: &str, unrecorded: bool, steer_pending: bool, queued: bool) -> String {
    if unrecorded {
        format!(
            "Sent to {to}.\nWarning: the agent has this message, but rein could not save it, so it is missing from the transcript. Do not send it again."
        )
    } else if steer_pending {
        format!("Sent to {to}. The agent reads it at its next step.")
    } else if queued {
        format!("Queued for {to}. It goes out when this turn ends.")
    } else {
        format!("Sent to {to}.")
    }
}

/// Runs one thread subcommand and returns what to print.
pub(super) async fn run(config: &Config, command: ThreadCommand, json: bool) -> Result<String> {
    match command {
        ThreadCommand::List {
            provider,
            search,
            archived,
            children,
            limit,
        } => {
            let mut client = Client::connect(config).await?;
            let answer = client
                .request(ClientRequest::ListThreads {
                    filter: ThreadFilter {
                        harness: provider,
                        search,
                        include_snoozed: true,
                        include_children: children,
                        include_side_chats: children,
                        ..ThreadFilter::default()
                    },
                })
                .await?;
            client.close().await;
            let ResponseBody::Threads { mut threads, .. } = answer else {
                return Err(unexpected());
            };
            threads.retain(|thread| thread.lifecycle.archived_at.is_some() == archived);
            let total = threads.len();
            threads.truncate(limit);
            if json {
                return output::json(&json!({"threads": threads, "total": total}));
            }
            if threads.is_empty() {
                return Ok("No threads.".into());
            }
            let mut text = threads.iter().map(row).collect::<Vec<_>>().join("\n");
            if total > threads.len() {
                text.push_str(&format!(
                    "\n{} more. Use --limit to list them.",
                    total - threads.len()
                ));
            }
            Ok(text)
        }
        ThreadCommand::Show {
            thread,
            turns,
            before,
            tools,
        } => {
            let thread_id = ThreadId::new(thread);
            let mut client = Client::connect(config).await?;
            let (summary, mut transcript) =
                transcript::load(&mut client, &thread_id, turns, before).await?;
            client.close().await;
            if json {
                if !tools {
                    for row in &mut transcript.rows {
                        if let Body::Tool { call } = &mut row.body {
                            call.input = None;
                            call.output = None;
                        }
                    }
                }
                return output::json(&json!({
                    "thread": summary,
                    "rows": transcript.rows,
                    "earlier": transcript.earlier,
                }));
            }
            let mut text = row(&summary);
            if let Some(earlier) = transcript.earlier {
                text.push_str(&format!(
                    "\n\nOlder turns: reind thread show {} --before {earlier}",
                    output::line(summary.thread_id.as_str(), 80)
                ));
            }
            let conversation = conversation(&transcript, tools);
            text.push_str("\n\n");
            text.push_str(if conversation.is_empty() {
                "Nothing here yet."
            } else {
                &conversation
            });
            if summary.queued_count > 0 && before.is_none() {
                text.push_str(&format!(
                    "\n\n{} waiting to be sent.",
                    match summary.queued_count {
                        1 => "1 message is".to_owned(),
                        n => format!("{n} messages are"),
                    }
                ));
            }
            Ok(text)
        }
        ThreadCommand::Start(args) => {
            check_agent(args.provider, args.agent.as_deref())?;
            let folder = if args.chat {
                None
            } else {
                Some(folder(
                    args.project.as_deref().unwrap_or(std::path::Path::new(".")),
                )?)
            };
            let prompt = read_prompt(args.prompt)?;
            let mut client = Client::connect(config).await?;
            let (thread_id, turn_id, summary) = create(
                &mut client,
                NewThread {
                    harness: args.provider,
                    agent: args.agent,
                    model: args.model,
                    prompt,
                    folder,
                    mode: args.mode,
                    effort: args.effort,
                    fast: args.fast,
                    worktree: args.worktree.map(|branch| match branch {
                        Some(branch) => WorktreeRequest::Named(branch),
                        None => WorktreeRequest::Generated(true),
                    }),
                    from_origin: args.from_origin,
                    id: args.id,
                },
            )
            .await?;
            client.close().await;
            if json {
                return output::json(&json!({
                    "thread_id": thread_id,
                    "turn_id": turn_id,
                    "thread": summary,
                }));
            }
            Ok(format!(
                "Started {thread_id} on {}.\nFollow it with: reind thread show {thread_id}",
                summary_recipient(&summary)
            ))
        }
        ThreadCommand::Send {
            thread,
            prompt,
            steer,
            id,
        } => {
            let text = read_prompt(prompt)?;
            let thread_id = ThreadId::new(thread);
            let mut client = Client::connect(config).await?;
            let now = summary(&mut client, &thread_id).await?;
            if id.is_some() && !client.message_ids {
                bail!("the running reind is too old for --id. Update rein and try again.");
            }
            let id = id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
            let known = client.message_ids.then_some(id.as_str());
            let answer = client
                .request(ClientRequest::SendMessage {
                    thread_id: thread_id.clone(),
                    text,
                    attachments: Vec::new(),
                    steer,
                    turn_id: now.active_turn_id.clone().filter(|_| steer),
                    client_message_id: Some(id.clone()),
                })
                .await
                .map_err(|error| retry_hint(error, "The message", known))?;
            client.close().await;
            let ResponseBody::MessageAccepted {
                turn_id,
                queued_message_id,
                unrecorded,
                steer_pending,
                ..
            } = answer
            else {
                return Err(unexpected());
            };
            if json {
                return output::json(&json!({
                    "thread_id": thread_id,
                    "turn_id": turn_id,
                    "queued_message_id": queued_message_id,
                    "steer_pending": steer_pending,
                    "unrecorded": unrecorded,
                }));
            }
            Ok(accepted(
                &summary_recipient(&now),
                unrecorded,
                steer_pending,
                queued_message_id.is_some(),
            ))
        }
        ThreadCommand::Configure(args) => configure(config, args, json).await,
        ThreadCommand::Models { provider, refresh } => {
            let mut client = Client::connect(config).await?;
            let answer = client
                .request(ClientRequest::ListHarnessModels {
                    host: None,
                    refresh,
                    harness: provider,
                    agent_id: None,
                })
                .await?;
            client.close().await;
            let ResponseBody::HarnessModels { catalogs, .. } = answer else {
                return Err(unexpected());
            };
            if json {
                return output::json(&json!({"providers": catalogs}));
            }
            let mut out = Vec::new();
            for catalog in &catalogs {
                let mut head = catalog.harness.slug().to_owned();
                if let Some(agent) = &catalog.agent_id {
                    head.push_str(&format!(" --agent {}", output::line(agent, 80)));
                }
                match catalog.status {
                    HarnessModelStatus::Ready => {}
                    status => head.push_str(&format!(" ({})", output::word(&status))),
                }
                out.push(head);
                if let Some(error) = &catalog.error {
                    out.push(format!("    {}", output::line(error, 300)));
                }
                for model in &catalog.models {
                    let mut line = format!("    {}", output::line(&model.id, 160));
                    if model.is_default {
                        line.push_str(" (default)");
                    }
                    if !model.efforts.is_empty() {
                        line.push_str(&format!(
                            " · effort: {}",
                            output::line(&model.efforts.join(", "), 160)
                        ));
                    }
                    out.push(line);
                }
            }
            Ok(if out.is_empty() {
                "No providers found.".into()
            } else {
                out.join("\n")
            })
        }
    }
}

/// Changes a thread's settings, one request each, the provider first.
async fn configure(config: &Config, mut args: ConfigureArgs, json: bool) -> Result<String> {
    let thread_id = ThreadId::new(args.thread);
    let mut client = Client::connect(config).await?;
    let now = summary(&mut client, &thread_id).await?;
    if let Some(provider) = args.provider {
        check_agent(provider, args.agent.as_deref())?;
    }
    let harness = args.provider.unwrap_or(now.harness);
    let agent = if args.provider.is_some() {
        args.agent.clone()
    } else {
        now.agent_id.clone()
    };
    let switches = harness != now.harness
        || (harness == HarnessKind::Acp && agent.as_deref() != now.agent_id.as_deref());
    if let Some(model) = &mut args.model {
        let mut change = if changes_recipient(&now, harness, agent.as_deref(), model) {
            Move::Moves
        } else {
            Move::Stays
        };
        if change == Move::Stays && harness == HarnessKind::Acp {
            let models = match agent.as_deref() {
                Some(agent) => pi_models(&mut client, agent).await?,
                None => None,
            };
            if let Some(models) = models {
                change = pi_move(&now, model, &models);
                // Pin the provider used for this decision when Pi resolves
                // a short model name unambiguously.
                if model.trim() != now.model.trim()
                    && let Some(full) = pi_model(&models, model)
                {
                    *model = full.to_owned();
                }
            } else {
                change = acp_move(&now, model);
            }
        }
        let from = recipient(
            now.harness,
            now.agent_id.as_deref(),
            now.reported_model.as_deref().unwrap_or(&now.model),
        );
        let to = recipient(harness, agent.as_deref(), model);
        if let Some(statement) = sharing(change, &from, &to) {
            // The person may take a while: hold no connection meanwhile.
            client.close().await;
            output::agree(&statement, "--share-history", args.share_history)?;
            client = Client::connect(config).await?;
        }
    }

    let mut requests: Vec<(String, ClientRequest)> = Vec::new();
    if let Some(model) = args.model {
        let label = recipient(harness, agent.as_deref(), &model);
        requests.push(if switches {
            (
                format!("provider and model: {label}"),
                ClientRequest::SwitchThreadHarness {
                    thread_id: thread_id.clone(),
                    harness,
                    agent_id: agent,
                    model,
                },
            )
        } else {
            (
                format!("model: {label}"),
                ClientRequest::SetThreadModel {
                    thread_id: thread_id.clone(),
                    model,
                },
            )
        });
    }
    if let Some(effort) = args.effort {
        let label = format!("effort: {}", output::line(&effort, 60));
        requests.push((
            label,
            ClientRequest::SetThreadReasoningEffort {
                thread_id: thread_id.clone(),
                effort: (effort != "default").then_some(effort),
            },
        ));
    }
    if let Some(fast) = args.fast {
        requests.push((
            format!("fast: {}", if fast { "on" } else { "off" }),
            ClientRequest::SetThreadFast {
                thread_id: thread_id.clone(),
                fast,
            },
        ));
    }
    if let Some(mode) = args.mode {
        requests.push((
            format!("mode: {}", output::word(&mode)),
            ClientRequest::SetThreadRuntimeMode {
                thread_id: thread_id.clone(),
                mode,
            },
        ));
    }

    let mut done: Vec<String> = Vec::new();
    let mut dropped = Vec::new();
    for (label, request) in requests {
        match client.request(request).await {
            Ok(ResponseBody::ThreadSwitched { dropped: lost, .. }) => dropped = lost,
            Ok(_) => {}
            Err(error) if done.is_empty() => return Err(error.into()),
            Err(error) => {
                bail!("Changed {}. Not changed, {label}: {error}", done.join("; "))
            }
        }
        done.push(label);
    }
    let after = summary(&mut client, &thread_id).await?;
    client.close().await;
    if json {
        return output::json(&json!({"thread": after, "dropped": dropped}));
    }
    let mut text = format!("Changed {}.", done.join("; "));
    for setting in &dropped {
        text.push_str(&format!(
            "\nThe new provider has no {}, so {} no longer applies.",
            output::word(&setting.setting),
            output::line(&setting.value, 60)
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_and_modes_parse_by_their_own_names() {
        for harness in crate::harnesses::all_harness_kinds() {
            assert_eq!(parse_provider(harness.slug()), Ok(harness));
        }
        assert!(parse_provider("gpt").is_err());
        assert_eq!(parse_mode("Full-Access"), Ok(RuntimeMode::FullAccess));
        assert!(parse_mode("yolo").is_err());
    }

    #[test]
    fn only_an_acp_thread_names_an_agent() {
        assert!(check_agent(HarnessKind::Acp, None).is_err());
        assert!(check_agent(HarnessKind::Acp, Some("a")).is_ok());
        assert!(check_agent(HarnessKind::Codex, Some("a")).is_err());
        assert!(check_agent(HarnessKind::Codex, None).is_ok());
    }

    #[test]
    fn an_empty_message_is_never_sent() {
        assert!(read_prompt(" \n".into()).is_err());
        assert_eq!(read_prompt("go".into()).unwrap(), "go");
    }

    /// A thread on the ACP agent `pi`.
    fn pi_thread(model: &str, reported: Option<&str>) -> ThreadSummary {
        serde_json::from_value(json!({
            "thread_id": "thr_1",
            "host": "host_local",
            "harness": "acp",
            "agent_id": "pi",
            "title": "t",
            "workspace_path": "/tmp/work",
            "model": model,
            "reported_model": reported,
            "tab": "working",
            "pinned": false,
            "last_activity": "2026-01-01T00:00:00Z",
            "agent_state": "idle",
            "usage": rein_protocol::Usage::default(),
            "needs_attention": false,
            "unread": false
        }))
        .unwrap()
    }

    fn pi_list() -> Vec<String> {
        [
            "anthropic/opus",
            "anthropic/sonnet",
            "openai/gpt",
            "openai/shared",
            "openrouter/shared",
            "openrouter/openai/gpt",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn another_acp_agent_can_change_model_providers_under_one_id() {
        for (model, reported, wanted, expected) in [
            ("anthropic/x", None, "openai/y", Move::Unclear),
            ("anthropic/x", None, "y", Move::Unclear),
            ("x", None, "openai/y", Move::Unclear),
            ("anthropic/x", None, "anthropic/y", Move::Stays),
            ("x", None, "y", Move::Stays),
            ("default", Some("anthropic/x"), "openai/y", Move::Unclear),
            ("default", Some("openai/x"), "openai/y", Move::Stays),
        ] {
            let mut now = pi_thread(model, reported);
            now.agent_id = Some("custom".into());
            let change = acp_move(&now, wanted);
            assert_eq!(change, expected, "{model} -> {wanted}");
            assert_eq!(
                sharing(change, model, wanted).is_some(),
                expected == Move::Unclear
            );
        }
    }

    #[test]
    fn a_pi_thread_moves_when_its_model_provider_changes() {
        let models = pi_list();
        for (now, reported, wanted, expected) in [
            ("anthropic/opus", None, "anthropic/sonnet", Move::Stays),
            ("anthropic/opus", None, "openai/gpt", Move::Moves),
            // A bare id that one provider offers is that provider's.
            ("anthropic/opus", None, "sonnet", Move::Stays),
            ("opus", None, "gpt", Move::Moves),
            // The exact name wins over OpenRouter's id of the same spelling.
            ("openrouter/shared", None, "openai/gpt", Move::Moves),
            (
                "openrouter/shared",
                None,
                "openrouter/openai/gpt",
                Move::Stays,
            ),
            // The session's own report beats the selection.
            ("default", Some("anthropic/opus"), "sonnet", Move::Stays),
            ("default", Some("anthropic/opus"), "openai/gpt", Move::Moves),
            (
                "anthropic/opus",
                Some("openai/gpt"),
                "anthropic/opus",
                Move::Moves,
            ),
        ] {
            assert_eq!(
                pi_move(&pi_thread(now, reported), wanted, &models),
                expected,
                "{now} ({reported:?}) to {wanted}"
            );
        }
    }

    #[test]
    fn a_pi_model_nobody_can_place_is_asked_about() {
        let models = pi_list();
        for (now, reported, wanted) in [
            // Two providers offer it.
            ("openai/gpt", None, "shared"),
            ("shared", None, "openai/gpt"),
            // Pi did not list it: the part before the `/` could be an id's.
            ("anthropic/opus", None, "anthropic/new"),
            // Pi picks its default itself, and never said which one it runs.
            ("anthropic/opus", None, "default"),
            ("default", None, "anthropic/opus"),
        ] {
            assert_eq!(
                pi_move(&pi_thread(now, reported), wanted, &models),
                Move::Unclear,
                "{now} ({reported:?}) to {wanted}"
            );
        }
        // No list settles nothing, except that nothing changes.
        let thread = pi_thread("anthropic/opus", None);
        assert_eq!(pi_move(&thread, "anthropic/sonnet", &[]), Move::Unclear);
        assert_eq!(pi_move(&thread, "anthropic/opus", &[]), Move::Stays);
        assert_eq!(
            pi_move(&pi_thread("default", None), "Default", &[]),
            Move::Stays
        );
    }

    #[test]
    fn a_bare_pi_model_is_sent_with_the_provider_it_was_checked_for() {
        let models = pi_list();
        assert_eq!(pi_model(&models, " sonnet "), Some("anthropic/sonnet"));
        assert_eq!(pi_model(&models, "openai/gpt"), Some("openai/gpt"));
        assert_eq!(pi_model(&models, "shared"), None);
        assert_eq!(pi_model(&models, "default"), None);
        assert_eq!(pi_model(&["x/default".to_owned()], "default"), None);
    }

    #[test]
    fn only_a_move_that_may_share_the_conversation_asks() {
        assert_eq!(sharing(Move::Stays, "a", "b"), None);
        for change in [Move::Moves, Move::Unclear] {
            let text = sharing(change, "acp agent pi (a/x)", "acp agent pi (b/y)").unwrap();
            assert!(text.contains("(a/x) to acp agent pi (b/y)"), "{text}");
            assert!(text.contains("the conversation so far"), "{text}");
        }
    }

    #[test]
    fn a_delivered_message_without_a_transcript_row_warns_against_a_resend() {
        // It outranks every other state: the agent has the words already.
        for (steer_pending, queued) in [(false, false), (true, true)] {
            let text = accepted("codex (gpt-5)", true, steer_pending, queued);
            assert!(text.starts_with("Sent to codex (gpt-5)."), "{text}");
            assert!(text.contains("missing from the transcript"), "{text}");
            assert!(text.contains("Do not send it again"), "{text}");
        }
        assert_eq!(accepted("x", false, false, false), "Sent to x.");
        assert!(accepted("x", false, true, true).contains("next step"));
        assert!(accepted("x", false, false, true).starts_with("Queued for x."));
    }

    #[test]
    fn a_lost_answer_names_the_id_to_ask_again_with() {
        let lost = || RequestError::Lost("reind closed the connection".into());
        let text = retry_hint(lost(), "The start", Some("abc")).to_string();
        assert!(text.contains("--id abc"), "{text}");
        assert_eq!(
            retry_hint(lost(), "The message", None).to_string(),
            "reind closed the connection"
        );
    }
}
