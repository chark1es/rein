//! `conversation_import_scan` and `conversation_import`.
//!
//! One call imports one conversation, through
//! [`ImportService::import_session`]: the others of its project stay where
//! they are. A thread made here is marked as an agent's, so it cannot
//! coordinate other threads.

use std::sync::Arc;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::CallToolResult;
use rein_protocol::{ImportSource, ProtoError, ThreadId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{
    ANSWER_WITHIN, AgentToolsProvider, checked_prompt, explain, parse, structured,
};
use crate::import::ImportService;
use crate::threads::AcceptedMessage;

/// The most projects a scan lists.
const MAX_PROJECTS: usize = 100;
/// Conversations one answer lists.
pub(super) const MAX_SESSIONS: usize = 100;
pub(super) const DEFAULT_SESSIONS: usize = 20;
const MAX_WARNINGS: usize = 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanArgs {
    project_key: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportArgs {
    project_key: String,
    session_id: Option<String>,
    prompt: Option<String>,
}

fn import_error(error: ProtoError) -> ToolError {
    ToolError::tool(match error.hint {
        Some(hint) if !hint.is_empty() => {
            format!("{}. {hint}", error.message.trim_end_matches('.'))
        }
        _ => error.message,
    })
}

/// A given argument, trimmed; blank is refused rather than read as omitted.
fn filled<'a>(name: &str, value: &'a str) -> Result<&'a str, ToolError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(ToolError::invalid(format!("`{name}` is empty")));
    }
    Ok(value)
}

fn first(warnings: &[String]) -> &[String] {
    &warnings[..warnings.len().min(MAX_WARNINGS)]
}

fn source_name(source: ImportSource) -> &'static str {
    match source {
        ImportSource::ClaudeCode => "Claude Code",
        ImportSource::Codex => "Codex",
    }
}

impl AgentToolsProvider {
    fn importer(&self) -> Result<&Arc<ImportService>, ToolError> {
        self.import
            .as_ref()
            .ok_or_else(|| ToolError::tool("this build of rein cannot import conversations"))
    }

    pub(super) async fn import_scan(
        &self,
        scope: &McpScope,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let args: ScanArgs = parse(args)?;
        if let Some(key) = args.project_key.as_deref() {
            let key = filled("project_key", key)?;
            let limit = args.limit.unwrap_or(DEFAULT_SESSIONS);
            if !(1..=MAX_SESSIONS).contains(&limit) {
                return Err(ToolError::invalid(format!(
                    "limit must be 1 to {MAX_SESSIONS}"
                )));
            }
            return self
                .saved_sessions(scope, key, args.offset.unwrap_or(0), limit)
                .await;
        }
        if args.limit.is_some() || args.offset.is_some() {
            return Err(ToolError::invalid("limit and offset need project_key"));
        }
        let scan = self.importer()?.scan().await;
        let total = scan.projects.len();
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        for project in scan.projects.iter().take(MAX_PROJECTS) {
            lines.push(format!(
                "{} — {} of {} not imported yet, {}",
                project.name, project.importable, project.conversations, project.path
            ));
            rows.push(json!({
                "project_key": project.key,
                "name": project.name,
                "path": project.path,
                "git": project.git,
                "conversations": project.conversations,
                "importable": project.importable,
                "last_active": project.last_active,
            }));
        }
        if lines.is_empty() {
            lines.push("No saved conversations were found.".to_owned());
        }
        Ok(structured(
            lines.join("\n"),
            json!({
                "projects": rows,
                "total": total,
                "warnings": first(&scan.warnings),
            }),
        ))
    }

    /// One project's conversations, for the agent to choose from.
    async fn saved_sessions(
        &self,
        scope: &McpScope,
        key: &str,
        offset: usize,
        limit: usize,
    ) -> Result<CallToolResult, ToolError> {
        let page = self
            .importer()?
            .sessions(key, offset, limit)
            .await
            .map_err(import_error)?
            .ok_or_else(|| no_project(key))?;
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        for session in &page.sessions {
            let title = session
                .title
                .as_deref()
                .map(|title| self.redactor.title(title));
            // A thread this session may not reach is only said to exist.
            let thread_id = match &session.thread_id {
                Some(id) if self.authorized_target(scope, id).await.is_ok() => Some(id),
                _ => None,
            };
            let imported = session.thread_id.is_some();
            lines.push(format!(
                "{} — {}, {}, {}{}",
                title.as_deref().unwrap_or("(no request found)"),
                source_name(session.source),
                session.session_id.as_deref().unwrap_or("no session id"),
                session.last_active.format("%Y-%m-%d %H:%M UTC"),
                if imported { ", imported" } else { "" },
            ));
            rows.push(json!({
                "session_id": session.session_id,
                "source": session.source,
                "title": title,
                "last_active": session.last_active,
                "imported": imported,
                "thread_id": thread_id,
            }));
        }
        if lines.is_empty() {
            lines.push("No conversations here.".to_owned());
        }
        let next = page.more.then(|| offset.saturating_add(limit));
        Ok(structured(
            lines.join("\n"),
            json!({
                "project_key": page.project.key,
                "name": page.project.name,
                "sessions": rows,
                "next_offset": next,
                "warnings": first(&page.warnings),
            }),
        ))
    }

    pub(super) async fn import_conversation(
        &self,
        scope: &McpScope,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        let args: ImportArgs = parse(args)?;
        let key = filled("project_key", &args.project_key)?;
        let named = args
            .session_id
            .as_deref()
            .map(|id| filled("session_id", id))
            .transpose()?;
        let prompt = checked_prompt(args.prompt)?;
        let service = Arc::clone(self.importer()?);
        let found = service
            .find_session(key, named, caller)
            .await
            .map_err(import_error)?;
        let session = found.session.clone();
        let project = found.project.clone();
        // In its own task: a call the harness gives up on must not cut an
        // import off halfway.
        let import = tokio::spawn(async move { service.import_session(found).await });
        let done = match tokio::time::timeout_at(deadline, import).await {
            Ok(Ok(done)) => done.map_err(import_error)?,
            Ok(Err(error)) => {
                tracing::error!(%error, "an import did not finish");
                return Err(ToolError::tool("the import did not finish"));
            }
            // The id is in the answer because the newest conversation can be
            // another one by the time the agent asks again.
            Err(_) => {
                return Ok(structured(
                    match &session.session_id {
                        Some(id) => format!(
                            "Still importing. No message was sent. Call conversation_import again in a minute with session_id {id}; it is not imported twice."
                        ),
                        None => "Still importing. No message was sent. Call conversation_import with the same arguments again in a minute; it is not imported twice.".to_owned(),
                    },
                    json!({
                        "running": true,
                        "project_key": project.key,
                        "session_id": session.session_id,
                        "source": session.source,
                    }),
                ));
            }
        };
        let id = done.thread_id;
        if self.authorized_target(scope, &id).await.is_err() {
            return Err(ToolError::tool(
                "that conversation was imported before, as a thread this session cannot reach",
            ));
        }
        let title = self
            .redactor
            .title(&self.checkout_summary(&id).await?.title);
        let mut text = if done.created {
            format!("Imported \"{title}\" as thread {id}.")
        } else {
            format!("\"{title}\" was imported before, as thread {id}.")
        };
        let mut answer = json!({
            "running": false,
            "project_key": project.key,
            "thread_id": id,
            "title": title,
            "source": session.source,
            "session_id": session.session_id,
            "last_active": session.last_active,
            "new": done.created,
            "warnings": first(&done.warnings),
        });
        // The import stands whatever becomes of the message, so a failure
        // here is told beside it instead of hiding it.
        if let Some(prompt) = prompt {
            match self.continue_imported(caller, &id, &prompt).await {
                Ok(accepted) => {
                    let queued = accepted.queued_message_id.is_some();
                    text.push_str(if queued {
                        " It is working, so your message waits for its next turn."
                    } else {
                        " Your message started a turn."
                    });
                    answer["continued"] = json!({"turn_id": accepted.turn_id, "queued": queued});
                }
                Err(reason) => {
                    text.push_str(&format!(
                        " Your message was not sent: {}.",
                        reason.trim_end_matches('.')
                    ));
                    answer["continue_error"] = json!(reason);
                    let mut result = structured(text, answer);
                    result.is_error = true;
                    return Ok(result);
                }
            }
        }
        Ok(structured(text, answer))
    }

    async fn continue_imported(
        &self,
        caller: &ThreadId,
        thread_id: &ThreadId,
        prompt: &str,
    ) -> Result<AcceptedMessage, String> {
        if thread_id == caller {
            return Err("that conversation is this thread".into());
        }
        // ADR-225: after the person's Stop nothing starts there by itself.
        if self.manager.stopped_by_person(thread_id).await {
            return Err("the person stopped that thread and has not written to it since".into());
        }
        let title = self
            .checkout_summary(caller)
            .await
            .map_err(|error| error.message)?
            .title;
        self.manager
            .deliver_agent_message(
                thread_id,
                crate::threads::agent_delivery::AgentMessage {
                    from: caller,
                    title: &self.redactor.title(&title),
                    mark: None,
                    text: prompt,
                    attachments: Vec::new(),
                    mode: crate::threads::SendMode::Queue,
                    turn_id: None,
                    message_id: None,
                    after_stop: false,
                },
            )
            .await
            .map_err(explain)
    }
}

fn no_project(key: &str) -> ToolError {
    ToolError::tool(format!(
        "no saved conversations of `{key}`; conversation_import_scan without project_key lists the projects"
    ))
}
