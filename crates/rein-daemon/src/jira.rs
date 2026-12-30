//! Jira Cloud connections, project bindings and issue work.
//!
//! Built like the Linear service: an API token is validated once, stored in
//! the OS keychain or the encrypted secret file, and never returned. Which
//! Jira project a rein project uses is public metadata in `jira-projects.json`.
//!
//! Every write names an issue, reads it fresh and needs that issue's Jira
//! project to be bound to a project that still exists here. Who can read a
//! comment is decided by the caller and enforced by
//! [`rein_forge::jira::JiraClient::comment`]; this service never fills it in.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use chrono::Utc;
use rein_forge::ForgeError;
use rein_forge::jira::{JiraClient, JiraMove, WritableIssue, normalize_site};
use rein_protocol::issues::{ForgeIssueFilter, ForgeIssueUpdate, NewIssue};
use rein_protocol::jira::{
    JiraAccount, JiraCommentVisibility, JiraIssue, JiraIssueComment, JiraIssuePage,
    JiraIssueSummary, JiraIssueType, JiraProject, JiraProjectBinding, JiraProjectChoice,
};
use rein_protocol::{Project, ProtoError};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::create_private_dir;
use crate::forge::{ForgeServiceError, IssuePageCursor, SecretStore};

/// File holding public Jira connection metadata (never a token).
pub const ACCOUNTS_FILE: &str = "jira-accounts.json";
/// File holding each project's Jira project.
pub const PROJECTS_FILE: &str = "jira-projects.json";
/// Prefix of the encrypted token files, used without an OS keychain.
pub const TOKEN_PREFIX: &str = "jira-token-";
/// OS keychain service name for Jira tokens.
const KEYCHAIN_SERVICE: &str = "rein-jira";

type Result<T> = std::result::Result<T, ForgeServiceError>;

/// The daemon's Jira connections.
pub struct JiraService {
    accounts_path: PathBuf,
    projects_path: PathBuf,
    accounts: RwLock<Vec<JiraAccount>>,
    bindings: RwLock<Vec<JiraProjectBinding>>,
    tokens: SecretStore,
    /// Where requests go instead of the account's site, in tests.
    endpoint: Option<String>,
}

impl JiraService {
    /// Opens the service, reading public metadata from `data_dir`.
    pub fn open(data_dir: &Path) -> Result<Arc<Self>> {
        Self::open_with_endpoint(data_dir, None)
    }

    /// Opens the service with every request sent to `endpoint`, for tests.
    pub fn open_with_endpoint(data_dir: &Path, endpoint: Option<&str>) -> Result<Arc<Self>> {
        create_private_dir(data_dir)
            .map_err(|error| ForgeServiceError::Local(format!("prepare data dir: {error}")))?;
        let accounts_path = data_dir.join(ACCOUNTS_FILE);
        let projects_path = data_dir.join(PROJECTS_FILE);
        Ok(Arc::new(Self {
            accounts: RwLock::new(read_list(&accounts_path)?),
            bindings: RwLock::new(read_list(&projects_path)?),
            accounts_path,
            projects_path,
            tokens: SecretStore::new(data_dir, KEYCHAIN_SERVICE, TOKEN_PREFIX),
            endpoint: endpoint.map(ToOwned::to_owned),
        }))
    }

    /// Connected accounts, oldest first.
    pub fn list_accounts(&self) -> Vec<JiraAccount> {
        self.accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Validates a token and stores the connection. The same site and email
    /// again replaces that connection's token and keeps its bindings.
    pub async fn connect(&self, site: &str, email: &str, api_token: &str) -> Result<JiraAccount> {
        let site = normalize_site(site)?;
        let email = email.trim();
        let viewer = self.build(&site, email, api_token)?.viewer().await?;
        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let known = accounts
            .iter()
            .position(|known| known.site == site && known.email.eq_ignore_ascii_case(email));
        let account = JiraAccount {
            account_id: match known {
                Some(index) => accounts[index].account_id.clone(),
                None => format!("jira_{}", uuid::Uuid::now_v7().simple()),
            },
            site,
            email: email.to_owned(),
            name: viewer.name,
            created_at: Utc::now(),
        };
        let mut next = accounts.clone();
        match known {
            Some(index) => next[index] = account.clone(),
            None => next.push(account.clone()),
        }
        self.tokens.save(&account.account_id, api_token.trim())?;
        if let Err(error) = write_list(&self.accounts_path, &next) {
            if known.is_none() {
                self.tokens.remove(&account.account_id);
            }
            return Err(error);
        }
        *accounts = next;
        Ok(account)
    }

    // Keep removal, reconnection and a project switch outside the send.
    pub(crate) fn with_current<T>(
        &self,
        account: &JiraAccount,
        project: Option<&JiraProjectBinding>,
        send: impl FnOnce(bool) -> T,
    ) -> T {
        let accounts = self.accounts.read().unwrap_or_else(|e| e.into_inner());
        let mappings = self.bindings.read().unwrap_or_else(|e| e.into_inner());
        send(accounts.contains(account) && project.is_none_or(|p| mappings.contains(p)))
    }

    /// Forgets a connection, its token and every binding that used it.
    pub fn remove(&self, account_id: &str) -> Result<()> {
        {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let mut next = accounts.clone();
            next.retain(|account| account.account_id != account_id);
            if next.len() == accounts.len() {
                return Err(ForgeError::NotFound("no such Jira connection".into()).into());
            }
            write_list(&self.accounts_path, &next)?;
            *accounts = next;
        }
        let result = self.change_bindings(|bindings| {
            bindings.retain(|binding| binding.account_id != account_id);
        });
        self.tokens.remove(account_id);
        result
    }

    /// Jira projects one connection can browse, and whether there are more.
    pub async fn projects(&self, account_id: &str) -> Result<(Vec<JiraProject>, bool)> {
        Ok(self.client(account_id)?.projects().await?)
    }

    /// Each rein project's Jira project.
    pub fn bindings(&self) -> Vec<JiraProjectBinding> {
        self.bindings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Attaches a Jira project to a rein project, or detaches it with `None`.
    /// What the project is comes from Jira, not from the caller.
    pub async fn set_binding(
        &self,
        project_id: &str,
        choice: Option<&JiraProjectChoice>,
    ) -> Result<Option<JiraProjectBinding>> {
        let binding = match choice {
            Some(choice) => Some(JiraProjectBinding {
                project_id: project_id.to_owned(),
                account_id: choice.account_id.clone(),
                project: self
                    .client(&choice.account_id)?
                    .project(&choice.jira_project_id)
                    .await?,
            }),
            None => None,
        };
        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        // Removal may have passed the project lookup. Keep the account
        // through the local save so its cleanup always wins.
        let accounts = self.accounts.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(choice) = choice
            && !accounts.iter().any(|a| a.account_id == choice.account_id)
        {
            return Err(ForgeError::NotConfigured("no such Jira connection".into()).into());
        }
        self.change_bindings(|bindings| {
            bindings.retain(|known| known.project_id != project_id);
            bindings.extend(binding.clone());
        })?;
        Ok(binding)
    }

    /// Types a new issue of a project can have.
    pub(crate) async fn issue_types(
        &self,
        binding: &JiraProjectBinding,
    ) -> Result<Vec<JiraIssueType>> {
        let client = self.client(&binding.account_id)?;
        Ok(client.issue_types(&binding.project.id).await?)
    }

    /// Lists the issues of a project's Jira project.
    pub(crate) async fn list_issues(
        &self,
        binding: &JiraProjectBinding,
        filter: ForgeIssueFilter,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<(JiraProjectChoice, JiraIssuePage)> {
        let from = JiraProjectChoice {
            account_id: binding.account_id.clone(),
            jira_project_id: binding.project.id.clone(),
        };
        let list = IssuePageCursor::new(&binding.project_id, &from, filter, query)?;
        let after = list.read(cursor)?;
        let client = self.client(&from.account_id)?;
        let mut page = client
            .list_issues(&from.jira_project_id, filter, after, query)
            .await?;
        page.next_cursor = list.next(page.next_cursor);
        Ok((from, page))
    }

    /// Reads one issue, a page of its comments and its workflow's moves.
    pub async fn get_issue(
        &self,
        account_id: &str,
        issue_id: &str,
        comments_after: Option<&str>,
    ) -> Result<JiraIssue> {
        Ok(self
            .client(account_id)?
            .get_issue(issue_id, comments_after)
            .await?)
    }

    /// Reads one issue's summary.
    pub async fn summary(&self, account_id: &str, issue_id: &str) -> Result<JiraIssueSummary> {
        Ok(self.client(account_id)?.summary(issue_id).await?)
    }

    /// Files an issue in a project's Jira project.
    pub async fn create_issue(
        &self,
        projects: &[Project],
        project_id: &str,
        issue: &NewIssue,
        issue_type: Option<&str>,
        expected: Option<&rein_protocol::jira::JiraProjectChoice>,
    ) -> Result<JiraIssue> {
        // Use this very mapping for the write. A later settings change
        // cannot redirect it, and removing the mapping is a change too.
        let binding = self.binding(project_id);
        if let Some(seen) = expected
            && !binding.as_ref().is_ok_and(|row| {
                row.account_id == seen.account_id && row.project.id == seen.jira_project_id
            })
        {
            return Err(ForgeError::Conflict(
                "The Jira destination changed. Check the project before filing this issue.".into(),
            )
            .into());
        }
        let binding = binding?;
        self.check_owned(projects, &binding.account_id, &binding.project.id)?;
        let client = self.client(&binding.account_id)?;
        Ok(client
            .create_issue(&binding.project.id, issue, issue_type)
            .await?)
    }

    /// Changes an issue and reads it back.
    pub async fn update_issue(
        &self,
        projects: &[Project],
        account_id: &str,
        issue_id: &str,
        update: &ForgeIssueUpdate,
    ) -> Result<JiraIssue> {
        let (client, issue) = self.writable(projects, account_id, issue_id).await?;
        if let Some(expect) = &update.expect {
            let now = self.read_back(&client, &issue).await?;
            crate::forge::refuse_newer(expect.changed(
                &now.summary.title,
                &now.description,
                &now.summary.labels,
            ))?;
        }
        client.update_issue(&issue, update).await?;
        self.read_back(&client, &issue).await
    }

    /// Moves an issue through its workflow and reads it back. `false` says it
    /// already was there.
    pub async fn move_issue(
        &self,
        projects: &[Project],
        account_id: &str,
        issue_id: &str,
        to: &JiraMove,
    ) -> Result<(JiraIssue, bool)> {
        let (client, issue) = self.writable(projects, account_id, issue_id).await?;
        let moved = client.move_issue(&issue, to).await?;
        Ok((self.read_back(&client, &issue).await?, moved))
    }

    /// Posts a comment for exactly the audience named, or fails.
    pub async fn comment(
        &self,
        projects: &[Project],
        account_id: &str,
        issue_id: &str,
        body: &str,
        visibility: Option<JiraCommentVisibility>,
    ) -> Result<(JiraIssueSummary, JiraIssueComment)> {
        let (client, issue) = self.writable(projects, account_id, issue_id).await?;
        let comment = client.comment(&issue, body, visibility).await?;
        Ok((issue.summary().clone(), comment))
    }

    /// Whether a Jira project is bound to a project that still exists.
    pub fn owned(&self, projects: &[Project], account_id: &str, jira_project_id: &str) -> bool {
        self.bindings().iter().any(|binding| {
            binding.account_id == account_id
                && binding.project.id == jira_project_id
                && projects
                    .iter()
                    .any(|project| project.id == binding.project_id)
        })
    }

    /// The connection for a site: the one named, which must be of that site,
    /// or the only one there is.
    pub fn account_for_site(&self, account_id: Option<&str>, site: &str) -> Result<JiraAccount> {
        let mut accounts = self.list_accounts();
        accounts.retain(|account| {
            account.site == site && account_id.is_none_or(|id| account.account_id == id)
        });
        match accounts.len() {
            1 => Ok(accounts.remove(0)),
            0 => Err(ForgeError::NotConfigured(format!(
                "no Jira connection reads {site}; connect one in Settings → Source control"
            ))
            .into()),
            _ => Err(ForgeError::InvalidRequest(
                "several Jira connections read this site; name account_id".into(),
            )
            .into()),
        }
    }

    /// The site of one connection.
    pub fn site(&self, account_id: &str) -> Option<String> {
        self.list_accounts()
            .into_iter()
            .find(|account| account.account_id == account_id)
            .map(|account| account.site)
    }

    async fn read_back(&self, client: &JiraClient, issue: &WritableIssue) -> Result<JiraIssue> {
        let issue = issue.summary();
        client.get_issue(&issue.id, None).await.map_err(|error| {
            ForgeError::Parse(format!(
                "{} was changed but could not be read back: {error}",
                issue.key
            ))
            .into()
        })
    }

    async fn writable(
        &self,
        projects: &[Project],
        account_id: &str,
        issue_id: &str,
    ) -> Result<(JiraClient, WritableIssue)> {
        let client = self.client(account_id)?;
        let issue = client.writable(issue_id).await?;
        self.check_owned(projects, account_id, &issue.summary().jira_project_id)?;
        Ok((client, issue))
    }

    fn check_owned(&self, projects: &[Project], account_id: &str, project: &str) -> Result<()> {
        if self.owned(projects, account_id, project) {
            return Ok(());
        }
        Err(ForgeError::JiraForbidden {
            message: "this Jira project is not attached to a project on this computer, so its issues are read-only"
                .into(),
        }
        .into())
    }

    fn change_bindings(&self, change: impl FnOnce(&mut Vec<JiraProjectBinding>)) -> Result<()> {
        let mut bindings = self
            .bindings
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let mut next = bindings.clone();
        change(&mut next);
        write_list(&self.projects_path, &next)?;
        *bindings = next;
        Ok(())
    }

    pub(crate) fn binding(&self, project_id: &str) -> Result<JiraProjectBinding> {
        self.bindings()
            .into_iter()
            .find(|binding| binding.project_id == project_id)
            .ok_or_else(|| {
                ForgeError::NotConfigured(
                    "choose a Jira project for this project in Settings → Source control".into(),
                )
                .into()
            })
    }

    fn build(&self, site: &str, email: &str, api_token: &str) -> Result<JiraClient> {
        let endpoint = self.endpoint.as_deref().unwrap_or(site);
        Ok(JiraClient::with_endpoint(site, email, api_token, endpoint)?)
    }

    fn client(&self, account_id: &str) -> Result<JiraClient> {
        let account = self
            .list_accounts()
            .into_iter()
            .find(|account| account.account_id == account_id)
            .ok_or_else(|| ForgeError::NotConfigured("no such Jira connection".into()))?;
        let token = self.tokens.load(account_id)?.ok_or_else(|| {
            ForgeError::InvalidRequest(
                "the stored Jira API token is missing; connect Jira again".into(),
            )
        })?;
        self.build(&account.site, &account.email, &token)
    }
}

/// A Jira failure for the app. The shared hints talk about forges, and one of
/// them suggests a general comment, which on a service desk is a public one.
pub fn into_proto(error: ForgeServiceError) -> ProtoError {
    let hint = match &error {
        ForgeServiceError::Forge(error) => match error {
            ForgeError::NotConfigured(_) => {
                Some("Connect Jira and choose the project in Settings → Source control")
            }
            ForgeError::NotFound(_) => {
                Some("Check the issue and that this Jira account can see it")
            }
            ForgeError::Conflict(_) => Some("Refresh the issue and look at it in Jira"),
            ForgeError::InvalidRequest(_) => Some("Fix what the message names and try again"),
            ForgeError::Unsupported(_) => Some("Do this one in Jira"),
            ForgeError::Network(_) | ForgeError::Parse(_) | ForgeError::Http { .. } => {
                Some("Look at the issue in Jira before trying again")
            }
            ForgeError::JiraForbidden { .. } => Some(
                "Check which Jira project is chosen in Settings, and this account's permissions in Jira",
            ),
            _ => None,
        },
        _ => None,
    };
    let mut proto = error.into_proto();
    if let Some(hint) = hint {
        proto.hint = Some(hint.into());
    }
    proto
}

/// A damaged file is moved aside and reads as empty, so it never keeps the
/// daemon from starting (ADR-262).
fn read_list<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    crate::atomic_file::read_json(path)
        .map(Option::unwrap_or_default)
        .map_err(|error| ForgeServiceError::Local(format!("read {}: {error}", path.display())))
}

fn write_list<T: Serialize>(path: &Path, value: &[T]) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    crate::atomic_file::write_atomic(path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn token() -> String {
        ["fixture", "jira", "token"].join("-")
    }

    async fn get(server: &MockServer, at: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    fn project(id: &str) -> Project {
        Project {
            id: id.into(),
            host: rein_protocol::HostId::new("host_test"),
            path: "/work/widget".into(),
            name: "widget".into(),
            created_at: Utc::now(),
            git: true,
            repo: None,
        }
    }

    /// A connected account with the service desk project `OPS` bound to
    /// `proj_1`.
    async fn bound(server: &MockServer, data: &Path) -> (Arc<JiraService>, String) {
        get(
            server,
            "/rest/api/3/myself",
            json!({"accountId": "alice", "displayName": "Alice Example"}),
        )
        .await;
        get(
            server,
            "/rest/api/3/project/10000",
            json!({"id": "10000", "key": "OPS", "name": "Operations", "projectTypeKey": "service_desk"}),
        )
        .await;
        let service = JiraService::open_with_endpoint(data, Some(&server.uri())).unwrap();
        let account = service
            .connect("acme", "alice@example.test", &token())
            .await
            .unwrap();
        let choice = JiraProjectChoice {
            account_id: account.account_id.clone(),
            jira_project_id: "10000".into(),
        };
        service.set_binding("proj_1", Some(&choice)).await.unwrap();
        (service, account.account_id)
    }

    #[tokio::test]
    async fn a_jira_page_keeps_the_mapping_it_read_and_refuses_another_projects_cursor() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [], "nextPageToken": "raw:after"
            })))
            .expect(2)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (service, account) = bound(&server, dir.path()).await;
        let selected = service.binding("proj_1").unwrap();
        // Settings change after the selection, before the page returns.
        service
            .change_bindings(|rows| rows[0].project.id = "20000".into())
            .unwrap();
        let filter = ForgeIssueFilter::Open;
        let (from, page) = service
            .list_issues(&selected, filter, None, None)
            .await
            .unwrap();
        assert_eq!(from.account_id, account);
        assert_eq!(from.jira_project_id, "10000");
        let cursor = page.next_cursor.as_deref().unwrap();
        service
            .list_issues(&selected, filter, Some(cursor), None)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: Value = requests.last().unwrap().body_json().unwrap();
        assert!(
            body["jql"]
                .as_str()
                .unwrap()
                .contains(&from.jira_project_id)
        );
        assert_eq!(body["nextPageToken"], "raw:after");
        let current = service.binding("proj_1").unwrap();
        for stale in [cursor, "raw:after"] {
            assert!(matches!(
                service
                    .list_issues(&current, filter, Some(stale), None)
                    .await,
                Err(ForgeServiceError::Forge(ForgeError::Conflict(_)))
            ));
        }
    }

    #[tokio::test]
    async fn a_token_is_stored_apart_and_connecting_again_keeps_the_binding() {
        let server = MockServer::start().await;
        let data = tempfile::tempdir().unwrap();
        let (service, account) = bound(&server, data.path()).await;
        for name in [ACCOUNTS_FILE, PROJECTS_FILE] {
            let text = std::fs::read_to_string(data.path().join(name)).unwrap();
            assert!(!text.contains(&token()), "{name}");
        }
        let again = service
            .connect(
                "https://acme.atlassian.net/jira",
                "Alice@example.test",
                &token(),
            )
            .await
            .unwrap();
        assert_eq!(again.account_id, account);
        assert_eq!(service.list_accounts().len(), 1);

        let reopened = JiraService::open_with_endpoint(data.path(), Some(&server.uri())).unwrap();
        let bindings = reopened.bindings();
        assert_eq!(bindings.len(), 1);
        // The key, name and kind are Jira's answer, not the caller's.
        assert_eq!(bindings[0].project.key, "OPS");
        assert!(bindings[0].project.service_desk);

        reopened.remove(&account).unwrap();
        assert!(reopened.bindings().is_empty());
        assert!(reopened.list_accounts().is_empty());
        assert!(reopened.client(&account).is_err());
        assert!(reopened.remove(&account).is_err());
    }

    #[tokio::test]
    async fn a_jira_project_no_project_uses_is_never_written_to() {
        let server = MockServer::start().await;
        let data = tempfile::tempdir().unwrap();
        let (service, account) = bound(&server, data.path()).await;
        let seen = JiraProjectChoice {
            account_id: "other-account".into(),
            jira_project_id: "10000".into(),
        };
        let error = service
            .create_issue(
                &[project("proj_1")],
                "proj_1",
                &NewIssue::default(),
                None,
                Some(&seen),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ForgeServiceError::Forge(ForgeError::Conflict(_))
        ));
        for (id, jira_project) in [("1", "10000"), ("2", "20000")] {
            get(
                &server,
                &format!("/rest/api/3/issue/{id}"),
                json!({"id": id, "key": format!("X-{id}"), "fields": {
                    "project": {"id": jira_project, "key": "X", "projectTypeKey": "service_desk"}
                }}),
            )
            .await;
        }
        let internal = Some(JiraCommentVisibility::Internal);
        // Another Jira project, then a rein project that is gone.
        for (projects, issue) in [(vec![project("proj_1")], "2"), (Vec::new(), "1")] {
            let error = service
                .comment(&projects, &account, issue, "Hi", internal)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("read-only"), "{error}");
        }
        let sent = server.received_requests().await.unwrap();
        assert!(sent.iter().all(|request| request.method.as_str() == "GET"));
    }

    #[test]
    fn no_hint_suggests_a_comment_customers_would_read() {
        for error in [
            ForgeError::Unsupported("no customer request".into()),
            ForgeError::JiraForbidden {
                message: "no".into(),
            },
            ForgeError::NotFound("gone".into()),
        ] {
            let hint = into_proto(error.into()).hint.unwrap_or_default();
            assert!(!hint.contains("general comment"), "{hint}");
        }
    }

    #[tokio::test]
    async fn an_account_is_only_used_for_its_own_site() {
        let server = MockServer::start().await;
        let data = tempfile::tempdir().unwrap();
        let (service, account) = bound(&server, data.path()).await;
        let generation = service.list_accounts().remove(0);
        assert!(service.with_current(&generation, None, |current| current));
        service.accounts.write().unwrap()[0].created_at += chrono::Duration::seconds(1);
        assert!(!service.with_current(&generation, None, |current| current));
        let site = "https://acme.atlassian.net";
        for named in [None, Some(account.as_str())] {
            let found = service.account_for_site(named, site).unwrap();
            assert_eq!(found.account_id, account);
        }
        assert!(
            service
                .account_for_site(Some(&account), "https://other.atlassian.net")
                .is_err()
        );
    }
}
