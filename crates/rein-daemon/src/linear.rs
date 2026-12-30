//! Linear connections, team selection and issue reads.
//!
//! An API key is validated once, stored in the OS keychain or the encrypted
//! secret file, and never returned: [`LinearAccount`] carries only the
//! workspace name and email. A project's team choice is public metadata and is
//! kept in `linear-projects.json`; the key is not part of it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use chrono::Utc;
use rein_forge::ForgeError;
use rein_forge::issues::{LINEAR_ENDPOINT, LinearClient};
use rein_protocol::ForgeCapabilities;
use rein_protocol::issues::{
    ForgeIssueCapabilities, ForgeIssueCloseReason, ForgeIssueFilter, ForgeIssueState,
    LinearAccount, LinearIssue, LinearIssueComment, LinearIssuePage, LinearIssueSummary,
    LinearProjectTeam, LinearTeam, LinearTeamChoice, NewIssue,
};

/// What Linear's issue tracker can do, reported as one capability row so the
/// Issues page hides what Linear would refuse.
pub fn capabilities() -> ForgeCapabilities {
    ForgeCapabilities {
        device_flow: false,
        review_threads: false,
        resolve_threads: false,
        nested_replies: false,
        inline_review_comments: false,
        checks: false,
        pipelines: false,
        diff_pagination: false,
        graphql: true,
        rerun_checks: false,
        conditional_poll: false,
        pull_request_actions: false,
        pull_request_review: false,
        pull_request_artifacts: false,
        issues: ForgeIssueCapabilities {
            read: true,
            // New issues and comments can be written here; the page does not
            // edit an existing issue's fields or state.
            write: false,
            comments: true,
            labels: false,
            assignees: false,
            close_reason: false,
            search: true,
            assigned_filter: true,
            created_filter: true,
            mentioning_filter: false,
            linked_pull_requests: true,
            create: true,
            expected_destination: true,
        },
    }
}

use crate::config::create_private_dir;
use crate::forge::{ForgeServiceError, IssuePageCursor, SecretStore};

/// File holding public Linear connection metadata (never a key).
pub const ACCOUNTS_FILE: &str = "linear-accounts.json";
/// File holding each project's chosen team.
pub const PROJECTS_FILE: &str = "linear-projects.json";
/// OS keychain service name for Linear keys.
const KEYCHAIN_SERVICE: &str = "rein-linear";

/// The daemon's Linear connections.
pub struct LinearService {
    accounts_path: PathBuf,
    projects_path: PathBuf,
    accounts: RwLock<Vec<LinearAccount>>,
    projects: RwLock<Vec<LinearProjectTeam>>,
    tokens: SecretStore,
    endpoint: String,
}

impl LinearService {
    /// Opens the service, reading public metadata from `data_dir`.
    pub fn open(data_dir: &Path) -> Result<Arc<Self>, ForgeServiceError> {
        let endpoint = std::env::var("REIN_LINEAR_ENDPOINT")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| LINEAR_ENDPOINT.to_owned());
        Self::open_with_endpoint(data_dir, &endpoint)
    }

    /// Opens the service with an explicit GraphQL endpoint, for tests.
    pub fn open_with_endpoint(
        data_dir: &Path,
        endpoint: &str,
    ) -> Result<Arc<Self>, ForgeServiceError> {
        create_private_dir(data_dir)
            .map_err(|error| ForgeServiceError::Local(format!("prepare data dir: {error}")))?;
        let accounts =
            read_json::<Vec<LinearAccount>>(&data_dir.join(ACCOUNTS_FILE))?.unwrap_or_default();
        let projects =
            read_json::<Vec<LinearProjectTeam>>(&data_dir.join(PROJECTS_FILE))?.unwrap_or_default();
        Ok(Arc::new(Self {
            accounts_path: data_dir.join(ACCOUNTS_FILE),
            projects_path: data_dir.join(PROJECTS_FILE),
            accounts: RwLock::new(accounts),
            projects: RwLock::new(projects),
            tokens: SecretStore::new(data_dir, KEYCHAIN_SERVICE, "linear-token-"),
            endpoint: endpoint.to_owned(),
        }))
    }

    /// Connected workspaces, oldest first.
    pub fn list_accounts(&self) -> Vec<LinearAccount> {
        self.accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Validates an API key and stores the connection.
    pub async fn connect(&self, api_key: &str) -> Result<LinearAccount, ForgeServiceError> {
        let client = LinearClient::with_endpoint(api_key, &self.endpoint)?;
        let viewer = client.viewer().await?;
        let account = LinearAccount {
            account_id: format!("lin_{}", uuid::Uuid::now_v7().simple()),
            name: viewer.name,
            email: viewer.email,
            created_at: Utc::now(),
        };
        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        self.tokens.save(&account.account_id, api_key.trim())?;
        {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            accounts.push(account.clone());
            if let Err(error) = write_json(&self.accounts_path, &*accounts) {
                accounts.retain(|candidate| candidate.account_id != account.account_id);
                self.tokens.remove(&account.account_id);
                return Err(error);
            }
        }
        Ok(account)
    }

    // Keep removal, reconnection and a project switch outside the send.
    pub(crate) fn with_current<T>(
        &self,
        account: &LinearAccount,
        project: Option<&LinearProjectTeam>,
        send: impl FnOnce(bool) -> T,
    ) -> T {
        let accounts = self.accounts.read().unwrap_or_else(|e| e.into_inner());
        let mappings = self.projects.read().unwrap_or_else(|e| e.into_inner());
        send(accounts.contains(account) && project.is_none_or(|p| mappings.contains(p)))
    }

    /// Forgets a connection, its key and every project choice that used it.
    pub fn remove(&self, account_id: &str) -> Result<(), ForgeServiceError> {
        {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let before = accounts.len();
            accounts.retain(|account| account.account_id != account_id);
            if accounts.len() == before {
                return Err(
                    ForgeError::NotFound(format!("no Linear connection {account_id}")).into(),
                );
            }
            write_json(&self.accounts_path, &*accounts)?;
        }
        let saved = {
            let mut projects = self
                .projects
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            projects.retain(|team| team.account_id != account_id);
            write_json(&self.projects_path, &*projects)
        };
        // The account is gone already, so its token goes whatever became of the rest.
        self.tokens.remove(account_id);
        saved
    }

    /// Teams one connection exposes.
    pub async fn teams(&self, account_id: &str) -> Result<Vec<LinearTeam>, ForgeServiceError> {
        let client = self.client(account_id)?;
        Ok(client.teams().await?)
    }

    /// Team choices, one per project at most.
    pub fn project_teams(&self) -> Vec<LinearProjectTeam> {
        self.projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Attaches a team to a project, or detaches it with `None`.
    ///
    /// The team's key and name are read from Linear, not trusted from the
    /// caller, so a stale client cannot label a mapping with a team that no
    /// longer exists.
    pub async fn set_project_team(
        &self,
        project_id: &str,
        team: Option<LinearProjectTeam>,
    ) -> Result<Option<LinearProjectTeam>, ForgeServiceError> {
        let Some(team) = team else {
            let mut projects = self
                .projects
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            projects.retain(|candidate| candidate.project_id != project_id);
            write_json(&self.projects_path, &*projects)?;
            return Ok(None);
        };
        let teams = self.teams(&team.account_id).await?;
        let verified = teams
            .into_iter()
            .find(|candidate| candidate.id == team.team_id)
            .ok_or_else(|| {
                ForgeError::NotFound(format!(
                    "Linear connection {} has no team {}",
                    team.account_id, team.team_id
                ))
            })?;
        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        let mapping = LinearProjectTeam {
            project_id: project_id.to_owned(),
            account_id: team.account_id,
            team_id: verified.id,
            team_key: verified.key,
            team_name: verified.name,
        };
        {
            // Removal may have passed the team lookup. Keep the account
            // through the local save so its cleanup always wins.
            let accounts = self.accounts.read().unwrap_or_else(|e| e.into_inner());
            if !accounts.iter().any(|a| a.account_id == mapping.account_id) {
                return Err(ForgeError::NotConfigured("no such Linear connection".into()).into());
            }
            let mut projects = self
                .projects
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            projects.retain(|candidate| candidate.project_id != project_id);
            projects.push(mapping.clone());
            write_json(&self.projects_path, &*projects)?;
        }
        Ok(Some(mapping))
    }

    /// Lists the issues of the team attached to a project.
    pub(crate) async fn list_issues(
        &self,
        mapping: &LinearProjectTeam,
        filter: ForgeIssueFilter,
        cursor: Option<&str>,
        query: Option<&str>,
    ) -> Result<(LinearTeamChoice, LinearIssuePage), ForgeServiceError> {
        let from = LinearTeamChoice {
            account_id: mapping.account_id.clone(),
            team_id: mapping.team_id.clone(),
        };
        let list = IssuePageCursor::new(&mapping.project_id, &from, filter, query)?;
        let after = list.read(cursor)?;
        let client = self.client(&from.account_id)?;
        let mut page = client
            .list_issues(&from.team_id, filter, after, query)
            .await?;
        page.next_cursor = list.next(page.next_cursor);
        Ok((from, page))
    }

    /// Reads one issue and a page of its comments.
    pub async fn get_issue(
        &self,
        account_id: &str,
        issue_id: &str,
        comments_after: Option<&str>,
    ) -> Result<LinearIssue, ForgeServiceError> {
        let client = self.client(account_id)?;
        Ok(client.get_issue(issue_id, comments_after).await?)
    }

    /// Reads one issue's team id, for an ownership check.
    pub async fn team_id(
        &self,
        account_id: &str,
        issue_id: &str,
    ) -> Result<String, ForgeServiceError> {
        let client = self.client(account_id)?;
        Ok(client.team_id(issue_id).await?)
    }

    /// Reads one issue for a linked thread, resolving the account itself.
    pub async fn get_linked_issue(
        &self,
        account_id: &str,
        issue_id: &str,
    ) -> Result<LinearIssue, ForgeServiceError> {
        self.get_issue(account_id, issue_id, None).await
    }

    /// Posts a comment.
    pub async fn comment(
        &self,
        account_id: &str,
        issue_id: &str,
        body: &str,
    ) -> Result<LinearIssueComment, ForgeServiceError> {
        let client = self.client(account_id)?;
        Ok(client.create_comment(issue_id, body).await?)
    }

    /// Files an issue in the team attached to a project.
    pub async fn create_issue(
        &self,
        project_id: &str,
        issue: &NewIssue,
        expected: Option<&rein_protocol::issues::LinearTeamChoice>,
    ) -> Result<LinearIssue, ForgeServiceError> {
        // Use this very mapping for the write. A later settings change
        // cannot redirect it, and removing the mapping is a change too.
        let mapping = self.mapping(project_id);
        if let Some(seen) = expected
            && !mapping
                .as_ref()
                .is_ok_and(|row| row.account_id == seen.account_id && row.team_id == seen.team_id)
        {
            return Err(ForgeError::Conflict(
                "The Linear destination changed. Check the project before filing this issue."
                    .into(),
            )
            .into());
        }
        let mapping = mapping?;
        let client = self.client(&mapping.account_id)?;
        Ok(client.create_issue(&mapping.team_id, issue).await?)
    }

    /// Closes or reopens an issue through its team's workflow states. `false`
    /// says it already was in that state.
    pub async fn set_state(
        &self,
        account_id: &str,
        issue_id: &str,
        state: ForgeIssueState,
        reason: Option<ForgeIssueCloseReason>,
    ) -> Result<(LinearIssueSummary, bool), ForgeServiceError> {
        let client = self.client(account_id)?;
        Ok(client.set_state(issue_id, state, reason).await?)
    }

    /// Whether a team is attached to one of these projects.
    ///
    /// One team can be attached to several projects, so every matching choice
    /// counts: removing the first project must not take write access away
    /// while another one still uses the team.
    pub fn team_owned(
        &self,
        projects: &[rein_protocol::Project],
        account_id: &str,
        team_id: &str,
    ) -> bool {
        self.project_teams()
            .iter()
            .filter(|mapping| mapping.account_id == account_id && mapping.team_id == team_id)
            .any(|mapping| {
                projects
                    .iter()
                    .any(|project| project.id == mapping.project_id)
            })
    }

    pub(crate) fn mapping(&self, project_id: &str) -> Result<LinearProjectTeam, ForgeServiceError> {
        self.projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|candidate| candidate.project_id == project_id)
            .cloned()
            .ok_or_else(|| {
                ForgeError::NotConfigured(
                    "choose a Linear team for this project in Settings → Source control".into(),
                )
                .into()
            })
    }

    fn client(&self, account_id: &str) -> Result<LinearClient, ForgeServiceError> {
        let known = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|account| account.account_id == account_id);
        if !known {
            return Err(
                ForgeError::NotConfigured(format!("no Linear connection {account_id}")).into(),
            );
        }
        let key = self.tokens.load(account_id)?.ok_or_else(|| {
            ForgeError::InvalidRequest(
                "the stored Linear key is missing; connect Linear again".into(),
            )
        })?;
        Ok(LinearClient::with_endpoint(&key, &self.endpoint)?)
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, ForgeServiceError> {
    crate::atomic_file::read_json(path)
        .map_err(|error| ForgeServiceError::Local(format!("read {}: {error}", path.display())))
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), ForgeServiceError> {
    let bytes = serde_json::to_vec_pretty(value)?;
    crate::atomic_file::write_atomic(path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    #[tokio::test]
    async fn a_key_is_validated_stored_and_never_returned() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {"viewer": {"name": "Alice", "email": "alice@example.test", "organization": {"name": "Acme"}}}
            })))
            .mount(&server)
            .await;
        let dir = home();
        let service =
            LinearService::open_with_endpoint(dir.path(), &format!("{}/graphql", server.uri()))
                .unwrap();
        let key = ["fixture", "lin", "ear"].join("-");
        let account = service.connect(&key).await.unwrap();
        assert_eq!(account.name, "Acme");
        let encoded = serde_json::to_string(&account).unwrap();
        assert!(!encoded.contains(&key));
        assert_eq!(service.list_accounts().len(), 1);
    }

    #[tokio::test]
    async fn a_linear_page_and_its_cursor_name_the_queried_team() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "viewer": {"name": "Alice", "email": "alice@example.test", "organization": {"name": "Acme"}},
                    "issues": {"nodes": [], "pageInfo": {"hasNextPage": true, "endCursor": "raw:after"}}
                }
            })))
            .expect(3)
            .mount(&server)
            .await;
        let dir = home();
        let service =
            LinearService::open_with_endpoint(dir.path(), &format!("{}/graphql", server.uri()))
                .unwrap();
        let account = service
            .connect(&["fixture", "lin", "ear"].join("-"))
            .await
            .unwrap();
        let mut team = LinearProjectTeam {
            project_id: "proj_1".into(),
            account_id: account.account_id.clone(),
            team_id: "team_1".into(),
            team_key: "ENG".into(),
            team_name: "Engineering".into(),
        };
        let filter = ForgeIssueFilter::Open;
        let (from, page) = service
            .list_issues(&team, filter, None, None)
            .await
            .unwrap();
        assert_eq!(from.account_id, account.account_id);
        let cursor = page.next_cursor.as_deref().unwrap();
        service
            .list_issues(&team, filter, Some(cursor), None)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = requests.last().unwrap().body_json().unwrap();
        assert_eq!(body["variables"]["teamId"], from.team_id);
        assert_eq!(body["variables"]["after"], "raw:after");

        team.team_id = "team_2".into();
        assert!(matches!(
            service.list_issues(&team, filter, Some(cursor), None).await,
            Err(ForgeServiceError::Forge(ForgeError::Conflict(_)))
        ));
        team.team_id = from.team_id;
        team.account_id = "other".into();
        assert!(matches!(
            service.list_issues(&team, filter, Some(cursor), None).await,
            Err(ForgeServiceError::Forge(ForgeError::Conflict(_)))
        ));
    }

    #[tokio::test]
    async fn damaged_files_are_set_aside_and_saves_still_work() {
        for damaged in crate::atomic_file::DAMAGED {
            let dir = home();
            std::fs::write(dir.path().join(ACCOUNTS_FILE), damaged).unwrap();
            std::fs::write(dir.path().join(PROJECTS_FILE), damaged).unwrap();
            let service = LinearService::open(dir.path()).unwrap();
            assert!(service.list_accounts().is_empty());
            assert!(service.project_teams().is_empty());
            assert_eq!(
                crate::atomic_file::set_aside_in(dir.path()),
                [damaged.to_vec(), damaged.to_vec()]
            );
            service.set_project_team("proj_1", None).await.unwrap();
            assert_eq!(
                std::fs::read(dir.path().join(PROJECTS_FILE)).unwrap(),
                b"[]"
            );
        }
    }

    #[tokio::test]
    async fn removing_a_connection_drops_its_project_choices() {
        let dir = home();
        let service = LinearService::open(dir.path()).unwrap();
        {
            let mut accounts = service.accounts.write().unwrap();
            accounts.push(LinearAccount {
                account_id: "lin_1".into(),
                name: "Acme".into(),
                email: None,
                created_at: Utc::now(),
            });
        }
        {
            let mut projects = service.projects.write().unwrap();
            projects.push(LinearProjectTeam {
                project_id: "proj_1".into(),
                account_id: "lin_1".into(),
                team_id: "team_1".into(),
                team_key: "ENG".into(),
                team_name: "Engineering".into(),
            });
        }
        let generation = service.list_accounts().remove(0);
        let project = service.mapping("proj_1").unwrap();
        let seen = rein_protocol::issues::LinearTeamChoice {
            account_id: project.account_id.clone(),
            team_id: "another-team".into(),
        };
        let error = service
            .create_issue("proj_1", &NewIssue::default(), Some(&seen))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ForgeServiceError::Forge(ForgeError::Conflict(_))
        ));
        assert!(service.with_current(&generation, Some(&project), |current| current));
        service.remove("lin_1").unwrap();
        assert!(!service.with_current(&generation, None, |current| current));
        assert!(!service.with_current(&generation, Some(&project), |current| current));
        assert!(service.project_teams().is_empty());
    }
}
