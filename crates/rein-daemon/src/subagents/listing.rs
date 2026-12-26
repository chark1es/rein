//! Listing another computer's top-level threads over the peer link.
//!
//! One read-only request, `threads_list`, beside the subagent ones on the
//! same authenticated session (ADR-157). A computer answers only while its own
//! `thread_coordination` switch is on, and sends the request only while it is
//! on, so turning it off on either one ends it. The switch is read per request
//! and again before anything is handed over.
//!
//! What leaves is a page of summaries: at most [`MAX_THREADS`] threads the
//! computer's own agents could reach (`permits_agent_control`), each text
//! redacted with this computer's redactor before it is cut. No message, id of
//! a running turn, or way to act on a thread travels.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rein_protocol::{HostId, Project, ThreadFilter, ThreadSection, ThreadSummary};
use serde::Serialize;

use super::follow::CallError;
use super::wire::{
    RemoteProject, RemotePullRequest, RemoteThread, RemoteThreadStatus, RemoteThreadsPage,
    RemoteThreadsQuery,
};
use super::{Inner, SubagentError, SubagentManager};
use crate::mcp_server::{AgentToolSettingsStore, Redactor};

const METHOD: &str = "threads_list";
/// Covers opening the link as well as the answer.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The most threads one page holds.
const MAX_THREADS: usize = 50;
/// The most projects one page names.
const MAX_PROJECTS: usize = 30;
// The longest texts sent, in characters. A full page stays under the
// transport's frame even when every character needs a JSON escape.
const MAX_TITLE: usize = 200;
const MAX_PATH: usize = 400;
const MAX_NAME: usize = 200;
const MAX_MODEL: usize = 100;

/// What this daemon needs to list threads for, and on, other computers.
#[derive(Clone)]
pub struct ThreadListing {
    /// Holds the person's `thread_coordination` switch.
    pub settings: Arc<AgentToolSettingsStore>,
    /// The daemon-wide redactor.
    pub redactor: Arc<Redactor>,
    /// This computer, whose threads may be listed.
    pub host: HostId,
}

/// A page of another computer's threads.
#[derive(Clone, Debug)]
pub struct RemoteThreads {
    /// The computer, as its authenticated key names it.
    pub host: HostId,
    /// Its name.
    pub name: String,
    /// What it answered.
    pub page: RemoteThreadsPage,
}

impl SubagentManager {
    /// Lets this computer list threads on the account's others and answer
    /// them, while the switch in `listing` is on. Called once by daemon
    /// assembly.
    pub fn set_thread_listing(&self, listing: ThreadListing) {
        let _ = self.inner.listing.set(listing);
    }

    /// Whether `computer` (an id or a name) is this one.
    pub fn is_this_computer(&self, computer: &str) -> Result<bool, SubagentError> {
        let local = self.inner.threads.local_host();
        self.inner.is_here(&HostId::new(computer), &local)
    }

    /// Asks `computer`, by host id, machine id or name, for a page of its
    /// threads.
    pub async fn remote_threads(
        &self,
        computer: &str,
        query: RemoteThreadsQuery,
    ) -> Result<RemoteThreads, SubagentError> {
        self.inner.allowed_listing()?;
        let peer = self.inner.resolve_peer(&HostId::new(computer))?;
        if !peer.online {
            return Err(SubagentError::Conflict(format!("{} is offline", peer.name)));
        }
        let limit = query.limit.clamp(1, MAX_THREADS);
        let params = serde_json::to_value(&query)
            .map_err(|error| SubagentError::Internal(error.to_string()))?;
        let answer = self
            .inner
            .call(&peer.host, METHOD, params, TIMEOUT)
            .await
            .map_err(|error| call_failure(error, &peer.name))?;
        // Turned off here while the other computer answered.
        self.inner.allowed_listing()?;
        let mut page: RemoteThreadsPage = serde_json::from_value(answer).map_err(|_| {
            SubagentError::Internal(format!(
                "{} sent a thread list this rein cannot read; update rein on both computers",
                peer.name
            ))
        })?;
        page.threads.truncate(limit);
        page.projects.truncate(MAX_PROJECTS);
        Ok(RemoteThreads {
            host: peer.host,
            name: peer.name,
            page,
        })
    }
}

impl Inner {
    /// The listing services while the person's switch is on here.
    fn allowed_listing(&self) -> Result<&ThreadListing, SubagentError> {
        self.listing
            .get()
            .filter(|listing| listing.settings.settings().thread_coordination == Some(true))
            .ok_or_else(|| {
                SubagentError::Conflict(
                    "agents may not work with other threads on this computer (Settings → Sharing \
                     & access)"
                        .into(),
                )
            })
    }

    /// Answers another computer's `threads_list`.
    pub(super) async fn threads_for_peer(
        &self,
        query: RemoteThreadsQuery,
    ) -> Result<RemoteThreadsPage, SubagentError> {
        let listing = self.allowed_listing()?;
        let limit = query.limit.clamp(1, MAX_THREADS);
        let projects = match self.projects.get() {
            Some(projects) => projects.list().await,
            None => Vec::new(),
        };
        let wanted = query
            .project
            .as_deref()
            .map(str::trim)
            .filter(|wanted| !wanted.is_empty());
        let project = match wanted {
            Some(wanted) => Some(project_named(&projects, wanted)?),
            None => None,
        };
        let filter = ThreadFilter {
            include_snoozed: true,
            ..ThreadFilter::default()
        };
        let mut page = RemoteThreadsPage::default();
        let mut skip = query.offset;
        for summary in self.threads.list_threads(&filter).await {
            let hidden = if summary.lifecycle.archived_at.is_some() {
                !query.include_archived
            } else {
                query.exclude_settled && summary.lifecycle.section == Some(ThreadSection::Settled)
            };
            if hidden || query.status.is_some_and(|status| !holds(status, &summary)) {
                continue;
            }
            if let Some(project) = project
                && !self.works_in(&summary, &project.path).await
            {
                continue;
            }
            if !self
                .threads
                .permits_agent_control(&summary.thread_id, &listing.host, None)
                .await
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if page.threads.len() == limit {
                page.more = true;
                break;
            }
            page.threads.push(brief(&summary, &listing.redactor));
        }
        page.projects = projects
            .iter()
            .take(MAX_PROJECTS)
            .map(|project| RemoteProject {
                project_id: project.id.clone(),
                name: text(&listing.redactor, &project.name, MAX_NAME),
                path: text(&listing.redactor, &project.path, MAX_PATH),
            })
            .collect();
        // Turned off while the list was read: nothing leaves.
        self.allowed_listing()?;
        Ok(page)
    }

    /// Whether a thread works in `folder`: in it, in a checkout the sidebar
    /// groups with it, or in a worktree made from it.
    async fn works_in(&self, summary: &ThreadSummary, folder: &str) -> bool {
        if folder.is_empty() {
            return false;
        }
        if Path::new(&summary.workspace_path).starts_with(folder)
            || summary
                .project_path
                .as_deref()
                .is_some_and(|path| Path::new(path).starts_with(folder))
        {
            return true;
        }
        let identity = self
            .threads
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
}

/// The registered project `wanted` names by id, folder or name.
fn project_named<'a>(projects: &'a [Project], wanted: &str) -> Result<&'a Project, SubagentError> {
    if let Some(project) = projects
        .iter()
        .find(|project| project.id == wanted || Path::new(&project.path) == Path::new(wanted))
    {
        return Ok(project);
    }
    let mut named = projects
        .iter()
        .filter(|project| project.name.eq_ignore_ascii_case(wanted));
    match (named.next(), named.next()) {
        (Some(project), None) => Ok(project),
        (None, _) => Err(SubagentError::NotFound(
            "no registered project has that id, folder or name; list the threads without project \
             to see the projects"
                .into(),
        )),
        (Some(_), Some(_)) => Err(SubagentError::Invalid(
            "several registered projects have that name; pass one by its project_id".into(),
        )),
    }
}

fn is_working(summary: &ThreadSummary) -> bool {
    summary.active_turn_id.is_some() || summary.lifecycle.working
}

fn holds(status: RemoteThreadStatus, summary: &ThreadSummary) -> bool {
    match status {
        RemoteThreadStatus::Working => is_working(summary),
        RemoteThreadStatus::NeedsAttention => summary.needs_attention,
        RemoteThreadStatus::Idle => !is_working(summary) && !summary.needs_attention,
    }
}

/// One thread as another computer sees it.
fn brief(summary: &ThreadSummary, redactor: &Redactor) -> RemoteThread {
    RemoteThread {
        thread_id: summary.thread_id.clone(),
        title: cut(redactor.title(&summary.title), MAX_TITLE),
        state: wire_name(&summary.agent_state),
        section: summary.lifecycle.section.as_ref().map(wire_name),
        archived_at: summary.lifecycle.archived_at,
        working: is_working(summary),
        needs_attention: summary.needs_attention,
        harness: wire_name(&summary.harness),
        model: text(redactor, &summary.model, MAX_MODEL),
        workspace_path: text(redactor, &summary.workspace_path, MAX_PATH),
        branch: summary
            .branch
            .as_deref()
            .map(|branch| text(redactor, branch, MAX_NAME)),
        pull_request: summary
            .pull_request
            .as_deref()
            .map(|pull| RemotePullRequest {
                repo: text(redactor, &pull.repo, MAX_NAME),
                number: pull.number,
                state: pull.state.as_ref().map(wire_name),
                checks: pull.checks.as_ref().map(wire_name),
            }),
        last_activity: summary.last_activity,
        queued_messages: summary.queued_count,
    }
}

/// `value` redacted, then cut to `max` characters.
fn text(redactor: &Redactor, value: &str, max: usize) -> String {
    cut(redactor.redact(value), max)
}

fn cut(value: String, max: usize) -> String {
    if value.chars().count() <= max {
        return value;
    }
    let mut short: String = value.chars().take(max - 1).collect();
    short.push('…');
    short
}

/// How `value` is written on the wire (`running_tool`).
fn wire_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn call_failure(error: CallError, computer: &str) -> SubagentError {
    match error {
        CallError::Refused(error) => error.into_error(computer),
        CallError::NotSent(reason) | CallError::Lost(reason) => {
            SubagentError::Conflict(format!("can't reach {computer}: {reason}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};
    use rein_harness::FakeHarness;
    use rein_protocol::mcp::AgentCapability;
    use rein_protocol::{HarnessKind, RuntimeMode, SubagentId, ThreadId};

    struct Studio {
        manager: SubagentManager,
        settings: Arc<AgentToolSettingsStore>,
        _data: tempfile::TempDir,
    }

    impl Studio {
        async fn new() -> Self {
            let data = tempfile::tempdir().expect("data");
            let host = HostId::new("host_studio");
            let mut catalog = crate::harnesses::StaticHarnessCatalog::new();
            catalog.register(Arc::new(FakeHarness::new()));
            let catalog: Arc<dyn crate::harnesses::HarnessCatalog> = Arc::new(catalog);
            let threads = Arc::new(
                ThreadManager::open(
                    Arc::new(
                        crate::journal::SqliteJournal::in_memory()
                            .await
                            .expect("journal"),
                    ),
                    Arc::clone(&catalog),
                    host.clone(),
                    ThreadManagerOptions::default(),
                    None,
                )
                .await
                .expect("threads"),
            );
            let manager = SubagentManager::in_memory(
                threads,
                catalog,
                data.path().to_path_buf(),
                Default::default(),
            )
            .await
            .expect("subagents");
            let settings = Arc::new(AgentToolSettingsStore::open(data.path(), host.clone()));
            manager.set_thread_listing(ThreadListing {
                settings: Arc::clone(&settings),
                redactor: Arc::new(Redactor::new()),
                host,
            });
            Self {
                manager,
                settings,
                _data: data,
            }
        }

        fn allow(&self, enabled: bool) {
            self.settings
                .set_capability(AgentCapability::ThreadCoordination, enabled)
                .expect("save the switch");
        }

        /// A thread whose first turn ended, so its place in the list is fixed.
        async fn thread(
            &self,
            prompt: &str,
            folder: &Path,
            subagent: Option<SubagentId>,
        ) -> ThreadId {
            let threads = &self.manager.inner.threads;
            let id = threads
                .create_thread(NewThread {
                    thread_id: None,
                    parent_thread_id: None,
                    subagent_id: subagent,
                    host: threads.local_host(),
                    harness: HarnessKind::ClaudeCode,
                    agent_id: None,
                    workspace_path: folder.display().to_string(),
                    model: "default".into(),
                    prompt: prompt.into(),
                    attachments: Vec::new(),
                    runtime_mode: RuntimeMode::ApprovalRequired,
                    reasoning_effort: None,
                    fast: false,
                    worktree: None,
                    start_from_origin: false,
                    chat: false,
                    start_id: None,
                })
                .await
                .expect("create thread")
                .thread_id;
            tokio::time::timeout(Duration::from_secs(10), async {
                while threads.turn_in_flight(&id).await {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the first turn ends");
            id
        }

        async fn list(
            &self,
            query: RemoteThreadsQuery,
        ) -> Result<RemoteThreadsPage, SubagentError> {
            self.manager.inner.threads_for_peer(query).await
        }
    }

    fn first(limit: usize) -> RemoteThreadsQuery {
        RemoteThreadsQuery {
            limit,
            ..RemoteThreadsQuery::default()
        }
    }

    #[tokio::test]
    async fn nothing_is_listed_unless_the_switch_is_on_here() {
        let studio = Studio::new().await;
        let folder = tempfile::tempdir().expect("folder");
        let id = studio.thread("Tune the build", folder.path(), None).await;

        let refused = studio.list(first(10)).await.expect_err("off by default");
        assert!(matches!(refused, SubagentError::Conflict(_)), "{refused:?}");
        // This computer's own switch also stops it asking others.
        let refused = studio
            .manager
            .remote_threads("Laptop", first(10))
            .await
            .expect_err("off here");
        assert!(matches!(refused, SubagentError::Conflict(_)), "{refused:?}");

        studio.allow(true);
        let page = studio.list(first(10)).await.expect("on");
        assert_eq!(page.threads.len(), 1);
        assert_eq!(page.threads[0].thread_id, id);

        studio.allow(false);
        assert!(studio.list(first(10)).await.is_err(), "off again");
        studio.manager.inner.threads.shutdown().await;
    }

    #[tokio::test]
    async fn a_daemon_without_the_switch_wired_lists_nothing() {
        let data = tempfile::tempdir().expect("data");
        let catalog: Arc<dyn crate::harnesses::HarnessCatalog> =
            Arc::new(crate::harnesses::StaticHarnessCatalog::new());
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                HostId::new("host_studio"),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::in_memory(
            threads,
            catalog,
            data.path().to_path_buf(),
            Default::default(),
        )
        .await
        .expect("subagents");
        assert!(manager.inner.threads_for_peer(first(10)).await.is_err());
    }

    #[tokio::test]
    async fn only_reachable_threads_are_listed_redacted_and_in_pages() {
        let studio = Studio::new().await;
        studio.allow(true);
        let folder = tempfile::tempdir().expect("folder");
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let secret = studio
            .thread(&format!("Rotate {token} now"), folder.path(), None)
            .await;
        let plain = studio.thread("Write docs", elsewhere.path(), None).await;
        // A child some computer delegated is not one of the person's threads.
        let child = studio
            .thread(
                "Delegated work",
                folder.path(),
                Some(SubagentId::new("sa_1")),
            )
            .await;

        let all = studio.list(first(10)).await.expect("list");
        let ids: Vec<&ThreadId> = all.threads.iter().map(|thread| &thread.thread_id).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&&secret) && ids.contains(&&plain), "{ids:?}");
        assert!(!ids.contains(&&child));
        assert!(!all.more);
        let sent = serde_json::to_string(&all).expect("json");
        assert!(!sent.contains(&token), "{sent}");
        assert!(sent.contains("Rotate "), "{sent}");

        let one = studio.list(first(1)).await.expect("first page");
        assert_eq!(one.threads.len(), 1);
        assert!(one.more);
        let two = studio
            .list(RemoteThreadsQuery {
                offset: 1,
                ..first(1)
            })
            .await
            .expect("second page");
        assert_eq!(two.threads.len(), 1);
        assert!(!two.more);
        assert_ne!(one.threads[0].thread_id, two.threads[0].thread_id);

        // The answering computer sets the bounds, whatever was asked.
        assert_eq!(
            studio.list(first(0)).await.expect("raised").threads.len(),
            1
        );
        let unknown = studio
            .list(RemoteThreadsQuery {
                project: Some("api".into()),
                ..first(10)
            })
            .await
            .expect_err("no such project");
        assert!(matches!(unknown, SubagentError::NotFound(_)), "{unknown:?}");
        studio.manager.inner.threads.shutdown().await;
    }

    #[test]
    fn a_full_page_fits_one_transport_frame() {
        // A control character is the longest a character gets in JSON.
        let long = |max: usize| cut("\u{1}".repeat(max * 2), max);
        assert_eq!(long(MAX_TITLE).chars().count(), MAX_TITLE);
        let thread = RemoteThread {
            thread_id: ThreadId::new_uuid_v7(),
            title: long(MAX_TITLE),
            state: "awaiting_approval".into(),
            section: Some("working".into()),
            archived_at: None,
            working: true,
            needs_attention: true,
            harness: "claude_code".into(),
            model: long(MAX_MODEL),
            workspace_path: long(MAX_PATH),
            branch: Some(long(MAX_NAME)),
            pull_request: Some(RemotePullRequest {
                repo: long(MAX_NAME),
                number: u32::MAX,
                state: Some("merged".into()),
                checks: Some("pending".into()),
            }),
            last_activity: chrono::Utc::now(),
            queued_messages: u32::MAX,
        };
        let project = RemoteProject {
            project_id: uuid::Uuid::now_v7().to_string(),
            name: long(MAX_NAME),
            path: long(MAX_PATH),
        };
        let page = RemoteThreadsPage {
            threads: vec![thread; MAX_THREADS],
            projects: vec![project; MAX_PROJECTS],
            more: true,
        };
        let frame =
            super::super::wire::response(u64::MAX, Ok(serde_json::to_value(&page).expect("page")));
        assert!(
            frame.len() < rein_transport::DEFAULT_MAX_FRAME_BYTES,
            "{}",
            frame.len()
        );
    }

    #[test]
    fn a_page_from_a_newer_computer_is_still_read() {
        let page: RemoteThreadsPage = serde_json::from_value(serde_json::json!({
            "threads": [{
                "thread_id": "th_1",
                "title": "Tune the build",
                "state": "a_state_from_later",
                "working": true,
                "needs_attention": false,
                "harness": "a_harness_from_later",
                "model": "default",
                "workspace_path": "/code/api",
                "last_activity": "2026-12-26T10:00:00Z",
                "a_field_from_later": 1,
            }],
        }))
        .expect("readable");
        assert_eq!(page.threads[0].state, "a_state_from_later");
        assert!(!page.more);
    }

    #[test]
    fn a_refusal_names_the_computer_that_gave_it() {
        let refused = CallError::Refused(super::super::wire::WireError {
            kind: "conflict".into(),
            message: "off".into(),
        });
        assert_eq!(call_failure(refused, "Studio").to_string(), "Studio: off");
        assert_eq!(
            call_failure(CallError::NotSent("it is offline".into()), "Studio").to_string(),
            "can't reach Studio: it is offline"
        );
    }
}
