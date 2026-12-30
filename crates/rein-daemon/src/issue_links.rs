//! Thread ↔ issue links.
//!
//! A link is durable metadata owned by the thread journal: the tracker scope
//! (a forge repository, a Linear team or a Jira project) and the provider
//! issue id. State is
//! always read live; a failed read is reported as such instead of being kept
//! from the last success. Unlike pull requests, an issue link starts no watch.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_forge::ForgeError;
use rein_protocol::issues::{IssueScope, LinearIssueSummary, LinkedIssueState, ThreadIssue};
use rein_protocol::jira::JiraIssueSummary;
use rein_protocol::{ForgeIssueSummary, ForgeRepoRef, ProtoError, ProtoErrorCode, ThreadId};
use serde::{Deserialize, Serialize};

use crate::forge::ForgeServiceError;
use crate::journal::{Journal, JournalError};
use crate::threads::ThreadManager;

/// One durable thread → issue link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLinkRecord {
    /// Thread that holds the link.
    pub thread_id: ThreadId,
    /// Account the daemon reads the issue with.
    pub account_id: String,
    /// Tracker coordinates.
    pub scope: IssueScope,
    /// Provider issue id: a decimal number for forge issues.
    pub issue_id: String,
    /// Human identifier stored when the link was made (`ENG-123` for Linear).
    #[serde(default)]
    pub identifier: Option<String>,
    /// Issue title stored when the link was made, used when a refresh fails.
    #[serde(default)]
    pub title: Option<String>,
    /// When the link was created.
    pub linked_at: DateTime<Utc>,
}

/// A failure while linking or reading an issue.
#[derive(Debug, thiserror::Error)]
pub enum IssueLinkError {
    /// The thread does not exist on this daemon.
    #[error("thread {0} was not found")]
    ThreadNotFound(String),
    /// The issue id is not valid for its tracker.
    #[error("{0}")]
    InvalidIssue(String),
    /// The tracker says the issue no longer exists (or is no longer visible).
    #[error("{0}")]
    IssueNotFound(String),
    /// The tracker failed.
    #[error("{0}")]
    Tracker(String),
    /// The journal failed.
    #[error("{0}")]
    Journal(String),
}

impl IssueLinkError {
    /// Maps the failure onto the protocol error class and a user hint.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::ThreadNotFound(message) => ProtoError::new(
                ProtoErrorCode::NotFound,
                message,
                "Refresh the thread list and try again",
            ),
            Self::InvalidIssue(message) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                message,
                "Pick the issue from the Issues page",
            ),
            Self::IssueNotFound(message) => ProtoError::new(
                ProtoErrorCode::NotFound,
                message,
                "Pick the issue again from the Issues page, or unlink it",
            ),
            Self::Tracker(message) => ProtoError::new(
                ProtoErrorCode::Internal,
                message,
                "Check the tracker connection and try again",
            ),
            Self::Journal(message) => ProtoError::new(
                ProtoErrorCode::Internal,
                message,
                "Check the daemon log for journal details",
            ),
        }
    }
}

impl From<JournalError> for IssueLinkError {
    fn from(error: JournalError) -> Self {
        Self::Journal(error.to_string())
    }
}

impl From<ForgeServiceError> for IssueLinkError {
    fn from(error: ForgeServiceError) -> Self {
        match error {
            ForgeServiceError::Forge(error) => Self::from(error),
            other => Self::Tracker(other.to_string()),
        }
    }
}

impl From<ForgeError> for IssueLinkError {
    fn from(error: ForgeError) -> Self {
        match error {
            ForgeError::NotFound(message) => Self::IssueNotFound(message),
            other => Self::Tracker(other.to_string()),
        }
    }
}

/// The tracker reads the link service performs.
#[async_trait]
pub trait IssueSource: Send + Sync {
    /// Picks the account for a scope and returns its id.
    async fn resolve_account(
        &self,
        account_id: Option<&str>,
        scope: &IssueScope,
    ) -> Result<String, IssueLinkError>;

    /// Reads one forge issue's summary.
    async fn forge_issue(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeIssueSummary, IssueLinkError>;

    /// Reads one Linear issue's summary.
    async fn linear_issue(
        &self,
        account_id: &str,
        team_id: &str,
        issue_id: &str,
    ) -> Result<LinearIssueSummary, IssueLinkError>;

    /// Reads one Jira issue's summary.
    async fn jira_issue(
        &self,
        account_id: &str,
        issue_id: &str,
    ) -> Result<JiraIssueSummary, IssueLinkError>;

    /// The Jira service behind [`Self::jira_issue`], when there is one.
    fn jira(&self) -> Option<&Arc<crate::jira::JiraService>> {
        None
    }
}

/// What links need from the thread manager.
#[async_trait]
pub trait IssueThreadSink: Send + Sync {
    /// The thread's title, or `None` when it does not exist.
    async fn thread_title(&self, thread_id: &ThreadId) -> Option<String>;
}

/// The daemon's thread manager as a link sink.
pub struct ThreadTitleSink {
    manager: Arc<ThreadManager>,
}

impl ThreadTitleSink {
    /// Builds the sink for one manager.
    pub fn new(manager: Arc<ThreadManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl IssueThreadSink for ThreadTitleSink {
    async fn thread_title(&self, thread_id: &ThreadId) -> Option<String> {
        self.manager
            .thread_summary(thread_id)
            .await
            .map(|summary| summary.title)
    }
}

/// How long a linked issue's state read by a list is reused by the next list.
const LINKED_STATE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// How many linked issues one list reads at once.
const LINKED_READS_AT_ONCE: usize = 4;

/// The service behind issue link requests.
pub struct IssueLinkService {
    journal: Arc<dyn Journal>,
    source: Arc<dyn IssueSource>,
    sink: Arc<dyn IssueThreadSink>,
    /// Linked issue states a list read, keyed by account, tracker scope and
    /// issue, for [`LINKED_STATE_TTL`]. A failed read is never kept.
    states:
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, LinkedIssueState)>>,
}

fn state_key(account_id: &str, scope: &IssueScope, issue_id: &str) -> String {
    format!(
        "{account_id}\u{1f}{}\u{1f}{issue_id}",
        serde_json::to_string(scope).unwrap_or_default()
    )
}

impl IssueLinkService {
    /// Builds the service.
    pub fn new(
        journal: Arc<dyn Journal>,
        source: Arc<dyn IssueSource>,
        sink: Arc<dyn IssueThreadSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            journal,
            source,
            sink,
            states: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Links an issue after reading it once, so the caller gets current state.
    pub async fn link(
        &self,
        thread_id: &ThreadId,
        account_id: Option<&str>,
        scope: &IssueScope,
        issue_id: &str,
    ) -> Result<ThreadIssue, IssueLinkError> {
        if self.sink.thread_title(thread_id).await.is_none() {
            return Err(IssueLinkError::ThreadNotFound(
                thread_id.as_str().to_owned(),
            ));
        }
        let issue_id = issue_id.trim();
        if issue_id.is_empty() {
            return Err(IssueLinkError::InvalidIssue("the issue id is empty".into()));
        }
        let account_id = self.source.resolve_account(account_id, scope).await?;
        self.forget_state(&account_id, scope, issue_id);
        let state = self.read(&account_id, scope, issue_id).await?;
        // A Linear or Jira link keeps what people search for, so a failed refresh can
        // still name the issue instead of falling back to a provider UUID. A
        // forge link already has a readable number, so nothing is copied: its
        // title must stop showing once access to the repository is revoked.
        let (identifier, title) = match &state {
            LinkedIssueState::Forge { .. } => (None, None),
            LinkedIssueState::Linear { issue } => {
                (Some(issue.identifier.clone()), Some(issue.title.clone()))
            }
            LinkedIssueState::Jira { issue } => {
                (Some(issue.key.clone()), Some(issue.title.clone()))
            }
        };
        let record = IssueLinkRecord {
            thread_id: thread_id.clone(),
            account_id,
            scope: scope.clone(),
            issue_id: issue_id.to_owned(),
            identifier,
            title,
            linked_at: Utc::now(),
        };
        crate::server::check_effect().map_err(|error| IssueLinkError::Tracker(error.message))?;
        self.journal.upsert_issue_link(&record).await?;
        Ok(ThreadIssue {
            scope: record.scope,
            issue_id: record.issue_id,
            account_id: record.account_id,
            state: Some(state),
            error: None,
            identifier: record.identifier,
            title: record.title,
            linked_at: record.linked_at,
        })
    }

    /// Links a forge issue the daemon has just read itself, such as the one a
    /// workflow started for. Nothing is read again: a forge link stores only
    /// where the issue is.
    pub async fn attach_forge_issue(
        &self,
        thread_id: &ThreadId,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), IssueLinkError> {
        if self.sink.thread_title(thread_id).await.is_none() {
            return Err(IssueLinkError::ThreadNotFound(
                thread_id.as_str().to_owned(),
            ));
        }
        let record = IssueLinkRecord {
            thread_id: thread_id.clone(),
            account_id: account_id.to_owned(),
            scope: IssueScope::Forge { repo: repo.clone() },
            issue_id: number.to_string(),
            identifier: None,
            title: None,
            linked_at: Utc::now(),
        };
        Ok(self.journal.upsert_issue_link(&record).await?)
    }

    /// The Jira service links are read with, for callers that also write.
    pub(crate) fn jira(&self) -> Option<&Arc<crate::jira::JiraService>> {
        self.source.jira()
    }

    /// Removes one link.
    pub async fn unlink(
        &self,
        thread_id: &ThreadId,
        scope: &IssueScope,
        issue_id: &str,
    ) -> Result<(), IssueLinkError> {
        self.journal
            .remove_issue_link(thread_id, scope, issue_id)
            .await?;
        if let Ok(mut states) = self.states.lock() {
            let suffix = state_key("", scope, issue_id);
            states.retain(|key, _| !key.ends_with(&suffix));
        }
        Ok(())
    }

    fn forget_state(&self, account_id: &str, scope: &IssueScope, issue_id: &str) {
        if let Ok(mut states) = self.states.lock() {
            states.remove(&state_key(account_id, scope, issue_id));
        }
    }

    /// One linked issue's state, from a list read in the last
    /// [`LINKED_STATE_TTL`] or from the tracker.
    async fn read_for_list(
        &self,
        account_id: &str,
        scope: &IssueScope,
        issue_id: &str,
    ) -> Result<LinkedIssueState, IssueLinkError> {
        let key = state_key(account_id, scope, issue_id);
        if let Some(state) = self.states.lock().ok().and_then(|states| {
            states
                .get(&key)
                .filter(|(at, _)| at.elapsed() < LINKED_STATE_TTL)
                .map(|(_, state)| state.clone())
        }) {
            return Ok(state);
        }
        let state = self.read(account_id, scope, issue_id).await?;
        if let Ok(mut states) = self.states.lock() {
            states.retain(|_, (at, _)| at.elapsed() < LINKED_STATE_TTL);
            states.insert(key, (std::time::Instant::now(), state.clone()));
        }
        Ok(state)
    }

    /// A thread's links as they are stored, oldest first. Reads no tracker.
    pub async fn records(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<IssueLinkRecord>, IssueLinkError> {
        Ok(self.journal.issue_links_for_thread(thread_id).await?)
    }

    /// Lists a thread's links with the latest tracker state.
    pub async fn list(&self, thread_id: &ThreadId) -> Result<Vec<ThreadIssue>, IssueLinkError> {
        if self.sink.thread_title(thread_id).await.is_none() {
            return Err(IssueLinkError::ThreadNotFound(
                thread_id.as_str().to_owned(),
            ));
        }
        let records = self.journal.issue_links_for_thread(thread_id).await?;
        // A few at a time, in the stored order: eight links used to be eight
        // reads in a row, each able to wait out a rate limit.
        use futures::StreamExt as _;
        let reads = futures::stream::iter(records)
            .map(|record| async move {
                let read = self
                    .read_for_list(&record.account_id, &record.scope, &record.issue_id)
                    .await;
                (record, read)
            })
            .buffered(LINKED_READS_AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        let mut issues = Vec::with_capacity(reads.len());
        for (record, read) in reads {
            match read {
                Ok(state) => issues.push(ThreadIssue {
                    scope: record.scope,
                    issue_id: record.issue_id,
                    account_id: record.account_id,
                    state: Some(state),
                    error: None,
                    identifier: record.identifier,
                    title: record.title,
                    linked_at: record.linked_at,
                }),
                Err(error) => {
                    let error = refresh_error(&record, &error);
                    issues.push(ThreadIssue {
                        scope: record.scope,
                        issue_id: record.issue_id,
                        account_id: record.account_id,
                        state: None,
                        error: Some(error),
                        identifier: record.identifier,
                        title: record.title,
                        linked_at: record.linked_at,
                    });
                }
            }
        }
        Ok(issues)
    }

    async fn read(
        &self,
        account_id: &str,
        scope: &IssueScope,
        issue_id: &str,
    ) -> Result<LinkedIssueState, IssueLinkError> {
        match scope {
            IssueScope::Forge { repo } => {
                let number = issue_id.parse::<u32>().map_err(|_| {
                    IssueLinkError::InvalidIssue(format!("{issue_id} is not a forge issue number"))
                })?;
                let issue = self.source.forge_issue(account_id, repo, number).await?;
                Ok(LinkedIssueState::Forge { issue })
            }
            IssueScope::Linear { team_id } => {
                let issue = self
                    .source
                    .linear_issue(account_id, team_id, issue_id)
                    .await?;
                Ok(LinkedIssueState::Linear { issue })
            }
            IssueScope::Jira { .. } => {
                let issue = self.source.jira_issue(account_id, issue_id).await?;
                Ok(LinkedIssueState::Jira { issue })
            }
        }
    }
}

/// The message a failed refresh shows.
///
/// Only a Linear or Jira miss is rewritten: the link names the issue from what
/// it stored (`ENG-123`), never by the provider id the refresh asked with. Other
/// forges already explain their own miss (for example, GitHub says the number
/// is a pull request), so their message is kept.
fn refresh_error(record: &IssueLinkRecord, error: &IssueLinkError) -> String {
    match (&record.scope, error) {
        (IssueScope::Linear { .. }, IssueLinkError::IssueNotFound(_)) => {
            match record.identifier.as_deref() {
                Some(identifier) => format!("{identifier} was not found in Linear"),
                None => "the Linear issue was not found".into(),
            }
        }
        (IssueScope::Jira { .. }, IssueLinkError::IssueNotFound(_)) => {
            match record.identifier.as_deref() {
                Some(key) => {
                    format!("{key} was not found in Jira, or this account cannot see it")
                }
                None => error.to_string(),
            }
        }
        _ => error.to_string(),
    }
}

/// The real tracker source: forge accounts, Linear and Jira connections.
pub struct TrackerIssueSource {
    forge: Arc<crate::forge::ForgeService>,
    linear: Arc<crate::linear::LinearService>,
    jira: Option<Arc<crate::jira::JiraService>>,
}

impl TrackerIssueSource {
    /// Builds the source over both services.
    pub fn new(
        forge: Arc<crate::forge::ForgeService>,
        linear: Arc<crate::linear::LinearService>,
    ) -> Self {
        Self {
            forge,
            linear,
            jira: None,
        }
    }

    /// Reads Jira issues too.
    pub fn with_jira(mut self, jira: Arc<crate::jira::JiraService>) -> Self {
        self.jira = Some(jira);
        self
    }

    fn connected_jira(&self) -> Result<&Arc<crate::jira::JiraService>, IssueLinkError> {
        self.jira
            .as_ref()
            .ok_or_else(|| IssueLinkError::Tracker("Jira is not available here".into()))
    }
}

#[async_trait]
impl IssueSource for TrackerIssueSource {
    async fn resolve_account(
        &self,
        account_id: Option<&str>,
        scope: &IssueScope,
    ) -> Result<String, IssueLinkError> {
        match scope {
            IssueScope::Forge { repo } => self
                .forge
                .resolve_account_id(account_id, repo)
                .map_err(IssueLinkError::from),
            IssueScope::Linear { .. } => {
                if let Some(account_id) = account_id {
                    return Ok(account_id.to_owned());
                }
                let accounts = self.linear.list_accounts();
                match accounts.as_slice() {
                    [only] => Ok(only.account_id.clone()),
                    [] => Err(IssueLinkError::Tracker(
                        "connect Linear in Settings → Source control first".into(),
                    )),
                    _ => Err(IssueLinkError::InvalidIssue(
                        "several Linear connections exist; name account_id".into(),
                    )),
                }
            }
            // The scope carries its site, so an account of another site can
            // never read an issue that only shares its number.
            IssueScope::Jira { site, .. } => Ok(self
                .connected_jira()?
                .account_for_site(account_id, site)?
                .account_id),
        }
    }

    async fn forge_issue(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeIssueSummary, IssueLinkError> {
        let issue = self.forge.get_issue(Some(account_id), repo, number).await?;
        Ok(issue.summary)
    }

    async fn linear_issue(
        &self,
        account_id: &str,
        _team_id: &str,
        issue_id: &str,
    ) -> Result<LinearIssueSummary, IssueLinkError> {
        let issue = self.linear.get_issue(account_id, issue_id, None).await?;
        Ok(issue.summary)
    }

    async fn jira_issue(
        &self,
        account_id: &str,
        issue_id: &str,
    ) -> Result<JiraIssueSummary, IssueLinkError> {
        Ok(self.connected_jira()?.summary(account_id, issue_id).await?)
    }

    fn jira(&self) -> Option<&Arc<crate::jira::JiraService>> {
        self.jira.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::SqliteJournal;
    use rein_protocol::ForgeKind;
    use rein_protocol::issues::LinearStateType;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct MockSource {
        repo: ForgeRepoRef,
        calls: Mutex<Vec<String>>,
        fail: Mutex<bool>,
        missing: Mutex<bool>,
        forge_missing: Mutex<bool>,
        /// How long each forge read takes, to measure how many overlap.
        delay: Mutex<Option<std::time::Duration>>,
        in_flight: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
    }

    impl MockSource {
        fn new() -> Self {
            Self {
                repo: ForgeRepoRef {
                    forge: ForgeKind::GitHub,
                    base_url: "https://github.com".into(),
                    owner: "acme".into(),
                    repo: "widget".into(),
                },
                calls: Mutex::new(Vec::new()),
                fail: Mutex::new(false),
                missing: Mutex::new(false),
                forge_missing: Mutex::new(false),
                delay: Mutex::new(None),
                in_flight: std::sync::atomic::AtomicUsize::new(0),
                peak: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl IssueSource for MockSource {
        async fn resolve_account(
            &self,
            account_id: Option<&str>,
            _scope: &IssueScope,
        ) -> Result<String, IssueLinkError> {
            Ok(account_id.unwrap_or("acct_1").to_owned())
        }

        async fn forge_issue(
            &self,
            _account_id: &str,
            repo: &ForgeRepoRef,
            number: u32,
        ) -> Result<ForgeIssueSummary, IssueLinkError> {
            self.calls.lock().unwrap().push(format!("forge:{number}"));
            let delay = *self.delay.lock().unwrap();
            if let Some(delay) = delay {
                use std::sync::atomic::Ordering::SeqCst;
                let now = self.in_flight.fetch_add(1, SeqCst) + 1;
                self.peak.fetch_max(now, SeqCst);
                tokio::time::sleep(delay).await;
                self.in_flight.fetch_sub(1, SeqCst);
            }
            if *self.forge_missing.lock().unwrap() {
                // GitHub's own words when the number is really a pull request,
                // through the same conversions a real forge miss takes.
                return Err(ForgeServiceError::Forge(ForgeError::NotFound(format!(
                    "#{number} is a pull request, not an issue"
                )))
                .into());
            }
            if *self.fail.lock().unwrap() {
                return Err(IssueLinkError::Tracker("forge is down".into()));
            }
            Ok(ForgeIssueSummary {
                repo: repo.clone(),
                number,
                title: "Dark mode flickers".into(),
                state: rein_protocol::ForgeIssueState::Open,
                author: "alice".into(),
                labels: Vec::new(),
                assignees: Vec::new(),
                comment_count: 1,
                updated_at: Some(Utc::now()),
                web_url: "https://github.com/acme/widget/issues/12".into(),
            })
        }

        async fn linear_issue(
            &self,
            _account_id: &str,
            _team_id: &str,
            issue_id: &str,
        ) -> Result<LinearIssueSummary, IssueLinkError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("linear:{issue_id}"));
            if *self.missing.lock().unwrap() {
                // The client's own error, wrapped the way the live refresh
                // path wraps it, through both production conversions.
                return Err(ForgeServiceError::Forge(ForgeError::NotFound(
                    "Linear issue was not found".into(),
                ))
                .into());
            }
            if *self.fail.lock().unwrap() {
                return Err(IssueLinkError::Tracker("linear is down".into()));
            }
            Ok(LinearIssueSummary {
                id: issue_id.into(),
                identifier: "ENG-1".into(),
                title: "Rate limit".into(),
                state_name: "In Progress".into(),
                state_type: LinearStateType::Started,
                team_id: "team_1".into(),
                team_key: "ENG".into(),
                assignees: Vec::new(),
                labels: Vec::new(),
                updated_at: Some(Utc::now()),
                url: "https://linear.app/acme/issue/ENG-1".into(),
            })
        }

        async fn jira_issue(
            &self,
            _account_id: &str,
            issue_id: &str,
        ) -> Result<JiraIssueSummary, IssueLinkError> {
            self.calls.lock().unwrap().push(format!("jira:{issue_id}"));
            if *self.missing.lock().unwrap() {
                return Err(ForgeServiceError::Forge(ForgeError::NotFound(
                    "the Jira issue was not found".into(),
                ))
                .into());
            }
            Ok(JiraIssueSummary {
                id: issue_id.into(),
                key: "OPS-1".into(),
                title: "Printer is on fire".into(),
                status_name: "To Do".into(),
                status_category: rein_protocol::JiraStatusCategory::ToDo,
                issue_type: "Task".into(),
                site: "https://acme.atlassian.net".into(),
                jira_project_id: "10000".into(),
                project_key: "OPS".into(),
                service_desk: true,
                author: "alice".into(),
                assignees: Vec::new(),
                labels: Vec::new(),
                updated_at: Some(Utc::now()),
                url: "https://acme.atlassian.net/browse/OPS-1".into(),
            })
        }
    }

    struct MockSink {
        threads: HashMap<String, String>,
    }

    #[async_trait]
    impl IssueThreadSink for MockSink {
        async fn thread_title(&self, thread_id: &ThreadId) -> Option<String> {
            self.threads.get(thread_id.as_str()).cloned()
        }
    }

    async fn service() -> (Arc<IssueLinkService>, Arc<MockSource>, Arc<SqliteJournal>) {
        let journal = Arc::new(SqliteJournal::in_memory().await.unwrap());
        let source = Arc::new(MockSource::new());
        let sink = Arc::new(MockSink {
            threads: HashMap::from([("th_1".to_owned(), "Fix flicker".to_owned())]),
        });
        (
            IssueLinkService::new(journal.clone(), source.clone(), sink),
            source,
            journal,
        )
    }

    #[tokio::test]
    async fn a_link_is_stored_and_its_state_is_read_again() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        let linked = service.link(&thread, None, &scope, "12").await.unwrap();
        assert!(matches!(linked.state, Some(LinkedIssueState::Forge { .. })));
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            source.calls.lock().unwrap().as_slice(),
            ["forge:12".to_owned(), "forge:12".to_owned()]
        );
    }

    /// A workflow's issue was just read by the trigger, so linking it asks the
    /// tracker nothing, and linking it again adds nothing.
    #[tokio::test]
    async fn a_known_forge_issue_is_linked_without_a_read() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        for _ in 0..2 {
            service
                .attach_forge_issue(&thread, "acc_1", &source.repo, 12)
                .await
                .unwrap();
        }
        assert!(source.calls.lock().unwrap().is_empty());
        let records = service.records(&thread).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].issue_id, "12");
        assert_eq!(records[0].account_id, "acc_1");
        assert!(matches!(
            service
                .attach_forge_issue(&ThreadId::new("th_gone"), "acc_1", &source.repo, 12)
                .await,
            Err(IssueLinkError::ThreadNotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_link_survives_a_restart_and_a_failed_read_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let thread = ThreadId::new("th_1");
        let source = Arc::new(MockSource::new());
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        {
            let journal = Arc::new(SqliteJournal::connect(&path).await.unwrap());
            let sink = Arc::new(MockSink {
                threads: HashMap::from([("th_1".to_owned(), "Fix flicker".to_owned())]),
            });
            let service = IssueLinkService::new(journal, source.clone(), sink);
            service.link(&thread, None, &scope, "12").await.unwrap();
        }
        let journal = Arc::new(SqliteJournal::connect(&path).await.unwrap());
        let sink = Arc::new(MockSink {
            threads: HashMap::from([("th_1".to_owned(), "Fix flicker".to_owned())]),
        });
        let service = IssueLinkService::new(journal, source.clone(), sink);
        *source.fail.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].state.is_none());
        assert!(
            listed[0]
                .error
                .as_deref()
                .unwrap()
                .contains("forge is down")
        );
    }

    #[tokio::test]
    async fn a_forge_link_stores_no_title_to_outlive_its_access() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        let linked = service.link(&thread, None, &scope, "12").await.unwrap();
        assert_eq!(linked.title, None);
        assert_eq!(linked.identifier, None);

        // Access to the repository is gone: the row must not keep showing the
        // issue's title from a copy taken at link time.
        *source.fail.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].state.is_none());
        assert_eq!(listed[0].title, None);
    }

    #[tokio::test]
    async fn a_linear_link_keeps_its_human_identifier_when_the_read_fails() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Linear {
            team_id: "team_1".into(),
        };
        let linked = service
            .link(&thread, None, &scope, "issue_uuid_1")
            .await
            .unwrap();
        assert_eq!(linked.identifier.as_deref(), Some("ENG-1"));
        assert_eq!(linked.title.as_deref(), Some("Rate limit"));

        // The tracker is briefly unreachable: the stored identity is all the
        // row has to name the issue, and it must not be the provider UUID.
        *source.fail.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].state.is_none());
        assert_eq!(listed[0].identifier.as_deref(), Some("ENG-1"));
        assert_eq!(listed[0].title.as_deref(), Some("Rate limit"));
        assert_eq!(listed[0].issue_id, "issue_uuid_1");
    }

    #[tokio::test]
    async fn a_link_written_before_the_identity_was_stored_reads_back_without_one() {
        let (service, source, journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Linear {
            team_id: "team_1".into(),
        };
        journal
            .upsert_issue_link(&IssueLinkRecord {
                thread_id: thread.clone(),
                account_id: "lin_1".into(),
                scope: scope.clone(),
                issue_id: "issue_uuid_1".into(),
                identifier: None,
                title: None,
                linked_at: Utc::now(),
            })
            .await
            .unwrap();
        *source.fail.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].state.is_none());
        assert_eq!(listed[0].identifier, None);
        assert_eq!(listed[0].title, None);
    }

    #[tokio::test]
    async fn a_missing_forge_issue_keeps_the_forges_own_reason() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        service.link(&thread, None, &scope, "12").await.unwrap();

        // GitHub answers a pull-request number with a reason worth keeping;
        // rewriting every forge miss to "issue #12 was not found" hides it.
        *source.forge_missing.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        let error = listed[0].error.as_deref().expect("the refresh reports why");
        assert_eq!(error, "#12 is a pull request, not an issue");
    }

    #[tokio::test]
    async fn a_missing_linear_issue_is_named_by_its_stored_identifier() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Linear {
            team_id: "team_1".into(),
        };
        service
            .link(&thread, None, &scope, "issue_uuid_1")
            .await
            .unwrap();

        // Linear no longer returns the issue. The refresh can only name it
        // from what the link stored: never the internal id it asked with.
        *source.missing.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        let error = listed[0].error.as_deref().expect("the refresh reports why");
        assert_eq!(error, "ENG-1 was not found in Linear");
        assert!(
            !error.contains("issue_uuid_1"),
            "the provider UUID must never reach the person: {error}"
        );
    }

    #[tokio::test]
    async fn a_jira_link_survives_the_journal_and_names_a_missing_issue_by_its_key() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = |site: &str| IssueScope::Jira {
            site: site.into(),
            jira_project_id: "10000".into(),
        };
        // Two sites number their issues alike; both links are kept.
        let (acme, other) = (
            scope("https://acme.atlassian.net"),
            scope("https://other.atlassian.net"),
        );
        let linked = service.link(&thread, None, &acme, "10001").await.unwrap();
        assert_eq!(linked.identifier.as_deref(), Some("OPS-1"));
        service.link(&thread, None, &other, "10001").await.unwrap();
        *source.missing.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].scope, acme);
        let error = listed[0].error.as_deref().expect("the refresh reports why");
        assert!(error.starts_with("OPS-1 was not found in Jira"), "{error}");

        service.unlink(&thread, &acme, "10001").await.unwrap();
        let left = service.records(&thread).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].scope, other);
    }

    #[tokio::test]
    async fn a_missing_legacy_linear_link_is_named_without_its_id() {
        let (service, source, journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Linear {
            team_id: "team_1".into(),
        };
        journal
            .upsert_issue_link(&IssueLinkRecord {
                thread_id: thread.clone(),
                account_id: "lin_1".into(),
                scope: scope.clone(),
                issue_id: "issue_uuid_1".into(),
                identifier: None,
                title: None,
                linked_at: Utc::now(),
            })
            .await
            .unwrap();
        *source.missing.lock().unwrap() = true;
        let listed = service.list(&thread).await.unwrap();
        let error = listed[0].error.as_deref().expect("the refresh reports why");
        assert_eq!(error, "the Linear issue was not found");
        assert!(!error.contains("issue_uuid_1"));
    }

    #[tokio::test]
    async fn a_second_list_soon_after_reuses_the_states_it_read() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        for number in ["12", "13", "14"] {
            service.link(&thread, None, &scope, number).await.unwrap();
        }
        source.calls.lock().unwrap().clear();
        let first = service.list(&thread).await.unwrap();
        assert_eq!(
            first
                .iter()
                .map(|issue| issue.issue_id.as_str())
                .collect::<Vec<_>>(),
            ["12", "13", "14"],
            "the stored order is kept"
        );
        assert_eq!(source.calls.lock().unwrap().len(), 3);
        let second = service.list(&thread).await.unwrap();
        assert_eq!(second.len(), 3);
        assert_eq!(
            source.calls.lock().unwrap().len(),
            3,
            "the second list read nothing again"
        );
        // Linking again reads afresh.
        service.link(&thread, None, &scope, "12").await.unwrap();
        service.list(&thread).await.unwrap();
        assert_eq!(source.calls.lock().unwrap().len(), 5);
    }

    /// Nine links are read a few at a time: more than one at once, never
    /// more than the cap, in the stored order.
    #[tokio::test]
    async fn a_list_reads_linked_issues_a_few_at_a_time() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        let numbers = (20..29)
            .map(|number| number.to_string())
            .collect::<Vec<_>>();
        for number in &numbers {
            service.link(&thread, None, &scope, number).await.unwrap();
        }
        *source.delay.lock().unwrap() = Some(std::time::Duration::from_millis(60));
        let listed = service.list(&thread).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|issue| issue.issue_id.clone())
                .collect::<Vec<_>>(),
            numbers,
            "the stored order is kept"
        );
        assert_eq!(
            source.peak.load(std::sync::atomic::Ordering::SeqCst),
            LINKED_READS_AT_ONCE,
            "reads overlap up to the cap"
        );
    }

    #[tokio::test]
    async fn an_unknown_thread_cannot_hold_a_link() {
        let (service, source, _journal) = service().await;
        let error = service
            .link(
                &ThreadId::new("th_missing"),
                None,
                &IssueScope::Forge {
                    repo: source.repo.clone(),
                },
                "12",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, IssueLinkError::ThreadNotFound(_)));
    }

    #[tokio::test]
    async fn unlink_removes_only_the_named_issue() {
        let (service, source, _journal) = service().await;
        let thread = ThreadId::new("th_1");
        let scope = IssueScope::Forge {
            repo: source.repo.clone(),
        };
        service.link(&thread, None, &scope, "12").await.unwrap();
        service.unlink(&thread, &scope, "12").await.unwrap();
        assert!(service.list(&thread).await.unwrap().is_empty());
    }
}
