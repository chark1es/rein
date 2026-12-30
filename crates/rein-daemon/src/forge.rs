//! Forge accounts, credentials and pull-request operations for the daemon.
//!
//! One [`rein_forge::Forge`] client is built per configured account and kept
//! for the lifetime of the daemon. Tokens never enter the wire contract: this
//! module stores them in the OS keychain when one is available and falls back
//! to the transport crate's encrypted `0600` secret file otherwise (ADR-016).
//!
//! The service also owns the small amount of state the protocol cannot express:
//! the set of PRs the UI is watching, their last checks signature, and a
//! background poller that emits [`rein_protocol::Event::ForgeChecksUpdated`]
//! with exponential backoff. Writes are appended to `forge-audit.jsonl` so a
//! user can see what the daemon did on their behalf.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use rein_forge::{
    Forge, ForgeError, ForgeHosts, ForgeViewer, PrPage, auth, client_for_with_budget,
    pr_context_for_agent, remote::validate_base_url, remote::validate_base_url_for,
    remote::validate_cloud_base_url, review_thread_for_agent,
};
use rein_protocol::{
    ForgeAccount, ForgeAgentTarget, ForgeCapabilityEntry, ForgeChecks, ForgeComment,
    ForgeCommentPage, ForgeCredentialSource, ForgeDeviceFlow, ForgeDeviceFlowStatus, ForgeDiffPage,
    ForgeHandoff, ForgeKind, ForgeNewPr, ForgePrAction, ForgePrActions, ForgePrFilter,
    ForgePullRequest, ForgeRemote, ForgeRepoRef, ForgeReviewComment, ForgeReviewVerdict,
    ProtoError, ProtoErrorCode, RuntimeMode, ThreadId,
};
use serde_json::json;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::config::create_private_dir;
use crate::threads::{ManagerError, NewThread, ThreadManager};
use crate::worktrees::create::PullRequestBase;

mod artifacts;
mod data_center;
mod issues;
mod pr_actions;
mod pr_review;
mod pull_requests;
mod stacks;

fn detect_repos(workspace: &Path, hosts: &ForgeHosts) -> Result<Vec<ForgeRemote>, ForgeError> {
    use crate::worktrees::git;
    let output = crate::process_tree::limited_output(
        git::read_command(workspace).args(["remote", "-v"]),
        git::observation_timeout(),
        1024 * 1024,
        git::spawn,
    )
    .map_err(|error| ForgeError::Local(format!("run git remote: {error:?}")))?;
    if !output.status.success() {
        return Err(ForgeError::Local(format!(
            "could not read git remotes in {}",
            workspace.display()
        )));
    }
    Ok(rein_forge::parse_repos(
        &String::from_utf8_lossy(&output.stdout),
        hosts,
    ))
}

pub use artifacts::ArtifactRef;
pub use issues::IssueFilterStore;
pub(crate) use issues::IssuePageCursor;

/// File holding public account metadata (never a token).
pub const ACCOUNTS_FILE: &str = "forge-accounts.json";
/// File holding custom host mappings (`forge-hosts.json`).
pub const HOSTS_FILE: &str = "forge-hosts.json";
/// Turns TanStack Source on when set to `1` or `true`.
///
/// It is an invite-only beta whose API may still change, so nothing of it
/// shows until the person who runs the daemon asks for it.
pub const TANSTACK_SOURCE_ENV: &str = "REIN_TANSTACK_SOURCE";
/// Append-only local audit trail for forge writes.
pub const AUDIT_FILE: &str = "forge-audit.jsonl";
/// OS keychain service name for forge tokens.
const KEYCHAIN_SERVICE: &str = "rein-forge";
/// Default watched-PR poll interval.
const DEFAULT_POLL_SECS: u64 = 30;
/// Maximum poll backoff after repeated failures.
const MAX_BACKOFF_SECS: u64 = 300;
/// How long a watched PR whose checks finished is polled after the last time
/// a client read it (ADR-123). Opening the PR again starts a new watch.
const WATCH_IDLE_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a watched PR is polled after the last client read even while its
/// checks still run: a check that never reports must not keep a poll alive.
const WATCH_MAX_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// How often a PR that a connected client still listens for is polled once
/// its time to live has passed (ADR-123). A PR page relies on pushed updates
/// and never reads its checks again, so it must keep getting them.
const LISTENED_POLL: Duration = Duration::from_secs(5 * 60);
/// How many of its most recently read PRs one connection keeps listening for.
/// A window left open for days reads many PRs and never says it left one.
const READS_PER_LISTENER: usize = 20;
/// How often an account imported from a CLI may re-read its token after the
/// forge rejected it.
const CLI_REIMPORT_INTERVAL: Duration = Duration::from_secs(60);
/// How long a repository write-ownership answer is reused.
const WRITE_OWNERSHIP_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// One checks snapshot broadcast to connected clients.
#[derive(Clone, Debug)]
pub struct ForgeChecksUpdate {
    pub(crate) generation: ForgeAccount,
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR number.
    pub number: u32,
    /// Latest snapshot.
    pub checks: ForgeChecks,
}

/// What a thread that starts on a pull request needs (ADR-266).
#[derive(Clone, Debug)]
pub struct PrStart {
    /// The account that read the pull request.
    pub account_id: String,
    /// What the agent is told about it, after the person's own words.
    pub context: String,
    /// Where its worktree starts.
    pub base: PullRequestBase,
}

/// Tells the agent where its checkout stands. The branch is not named here:
/// a branch name is somebody else's text, and the context quotes it.
const PR_START_NOTE: &str = "This checkout is on a new local branch at the pull request's head commit. That branch does not track the pull request: to update the pull request, push to its own branch, named above, explicitly.";
const FORK_START_NOTE: &str = "This checkout is on a new local branch at the pull request's head commit. The pull request comes from a fork: no hook, submodule or project setup of it has run, its Git LFS files are pointers, git runs none of its hooks or filters for you either, and its own agent configuration is not active (the person can change that with Run setup in the thread's menu). Its own branch is in the fork's repository.";

/// How an action is named in the audit trail, and what is kept of it.
fn audit_action(action: &ForgePrAction) -> (&'static str, serde_json::Value) {
    match action {
        ForgePrAction::Merge { method } => ("pr.merge", json!({"method": method})),
        ForgePrAction::Review { verdict, body } => (
            match verdict {
                ForgeReviewVerdict::Approve => "pr.approve",
                ForgeReviewVerdict::RequestChanges => "pr.request_changes",
            },
            json!({"chars": body.len()}),
        ),
        ForgePrAction::Close => ("pr.close", json!({})),
        ForgePrAction::Reopen => ("pr.reopen", json!({})),
        ForgePrAction::MarkReady => ("pr.mark_ready", json!({})),
        ForgePrAction::ResolveThread {
            thread_id,
            resolved,
        } => (
            if *resolved {
                "thread.resolve"
            } else {
                "thread.unresolve"
            },
            json!({"thread": thread_id}),
        ),
    }
}

/// The name of `action` in both audit trails.
pub fn action_name(action: &ForgePrAction) -> &'static str {
    audit_action(action).0
}

/// How an action ended, for both audit trails. `unknown` is a write that may
/// have gone through, and `not_sent` one that never left.
pub fn action_outcome<T>(result: &Result<T, ForgeServiceError>) -> &'static str {
    match result {
        Ok(_) => "done",
        Err(ForgeServiceError::Forge(ForgeError::Unanswered(_))) => "unknown",
        Err(ForgeServiceError::Forge(ForgeError::Network(_))) => "not_sent",
        Err(_) => "refused",
    }
}

/// A forge operation failure at the daemon boundary.
#[derive(Debug, thiserror::Error)]
pub enum ForgeServiceError {
    /// The forge layer failed.
    #[error(transparent)]
    Forge(#[from] ForgeError),
    /// The thread manager failed.
    #[error(transparent)]
    Threads(#[from] ManagerError),
    /// A git action before the forge call failed.
    #[error(transparent)]
    Git(#[from] crate::git_actions::GitActionError),
    /// Local storage failed.
    #[error("{0}")]
    Local(String),
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Account JSON failed to parse or serialise.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl ForgeServiceError {
    /// Maps the failure onto the protocol error class and a user hint.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::Threads(error) => error.into_proto(),
            Self::Git(error) => error.into_proto(),
            Self::Forge(error) => forge_proto_error(error),
            other => ProtoError::new(
                ProtoErrorCode::Internal,
                other.to_string(),
                "Check the daemon log for details",
            ),
        }
    }
}

fn forge_proto_error(error: ForgeError) -> ProtoError {
    let message = error.to_string();
    let (code, hint) = match &error {
        ForgeError::NotConfigured(_) => (
            ProtoErrorCode::NotFound,
            "Add the account in Settings → Forges, or set forge-hosts.json for a custom host",
        ),
        ForgeError::Unauthorized { .. } => (
            ProtoErrorCode::Unauthorized,
            "Replace the token for this account; it was rejected or has expired",
        ),
        ForgeError::Forbidden { .. } => (
            ProtoErrorCode::Forbidden,
            "The token lacks a required scope; see docs/forges.md for the minimal scopes",
        ),
        ForgeError::NotFound(_) => (
            ProtoErrorCode::NotFound,
            "Check the repository, PR number and that the token can see it",
        ),
        ForgeError::Conflict(_) => (
            ProtoErrorCode::Conflict,
            "The forge changed state; refresh and try again",
        ),
        ForgeError::InvalidRequest(_) => (
            ProtoErrorCode::InvalidRequest,
            "Fix the request; the message names the field the forge rejected",
        ),
        ForgeError::RateLimited { .. }
        | ForgeError::LinearRateLimited { .. }
        | ForgeError::JiraRateLimited { .. } => (
            ProtoErrorCode::RateLimited,
            "Wait for the reset, or add a second account with its own quota",
        ),
        ForgeError::LinearForbidden { .. } => (
            ProtoErrorCode::Forbidden,
            "Check the Linear workspace's permissions for this key",
        ),
        ForgeError::JiraForbidden { .. } => (
            ProtoErrorCode::Forbidden,
            "Check this account's permissions in the Jira project",
        ),
        ForgeError::Unsupported(_) => (
            ProtoErrorCode::Unsupported,
            "This forge cannot do that; use a general comment instead",
        ),
        ForgeError::Network(_) | ForgeError::Parse(_) => (
            ProtoErrorCode::Internal,
            "Check the daemon's network access and retry",
        ),
        ForgeError::Unanswered(_) => (
            ProtoErrorCode::DeliveryUnclear,
            "Look at it on the forge before you try again",
        ),
        ForgeError::Http { status, .. } if *status >= 500 => (
            ProtoErrorCode::Internal,
            "The forge is failing; retry later",
        ),
        ForgeError::Http { .. } => (
            ProtoErrorCode::InvalidRequest,
            "The forge rejected the request; the message has its answer",
        ),
        ForgeError::Local(_) => (
            ProtoErrorCode::Internal,
            "Check the workspace and the daemon log",
        ),
        ForgeError::TooLarge(_) => (
            ProtoErrorCode::Unsupported,
            "Open it on the forge's website instead",
        ),
    };
    ProtoError::new(code, message, hint)
}

/// Token storage shared by forge and Linear connections: OS keychain first,
/// encrypted file otherwise.
pub(crate) struct SecretStore {
    data_dir: PathBuf,
    keychain: bool,
    service: &'static str,
    prefix: &'static str,
}

impl SecretStore {
    pub(crate) fn new(data_dir: &Path, service: &'static str, prefix: &'static str) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            keychain: keyring::Entry::store_status().is_ok(),
            service,
            prefix,
        }
    }

    fn path(&self, account_id: &str) -> PathBuf {
        self.data_dir.join(format!("{}{account_id}", self.prefix))
    }

    pub(crate) fn save(&self, account_id: &str, token: &str) -> Result<(), ForgeServiceError> {
        if self.keychain {
            if let Ok(entry) = keyring::Entry::new(self.service, account_id) {
                if entry.set_password(token).is_ok() {
                    return Ok(());
                }
            }
        }
        rein_transport::keys::write_secret_file(&self.path(account_id), token.as_bytes())
            .map_err(|error| ForgeServiceError::Local(format!("store secret: {error}")))
    }

    pub(crate) fn load(&self, account_id: &str) -> Result<Option<String>, ForgeServiceError> {
        if self.keychain {
            // Carries a token 1.x stored under its old service name (ADR-066).
            if let Ok(Some(token)) = crate::legacy::keychain_get(self.service, account_id) {
                if !token.is_empty() {
                    return Ok(Some(token));
                }
            }
        }
        let bytes = rein_transport::keys::read_secret_file(&self.path(account_id))
            .map_err(|error| ForgeServiceError::Local(format!("read secret: {error}")))?;
        match bytes {
            Some(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).trim().to_owned())),
            None => Ok(None),
        }
    }

    pub(crate) fn remove(&self, account_id: &str) {
        if self.keychain {
            let _ = crate::legacy::keychain_delete(self.service, account_id);
        }
        if let Err(error) = rein_transport::keys::remove_secret_file(&self.path(account_id)) {
            tracing::warn!(%error, "could not remove a stored secret");
        }
    }
}

/// Local, append-only audit trail for forge writes.
struct ForgeAudit {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ForgeAudit {
    fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(AUDIT_FILE),
            lock: Mutex::new(()),
        }
    }

    fn record(
        &self,
        action: &str,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
        metadata: serde_json::Value,
    ) {
        let entry = json!({
            "at": Utc::now().to_rfc3339(),
            "action": action,
            "account": account_id,
            "repo": repo.full_name(),
            "forge": repo.forge.slug(),
            "base_url": repo.base_url,
            "number": number,
            "metadata": metadata,
        });
        let Ok(_guard) = self.lock.lock() else { return };
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        use std::io::Write as _;
        let _ = writeln!(file, "{entry}");
    }
}

/// A watched PR: the account that reads it, the repository and its number.
type WatchKey = (String, ForgeRepoRef, u32);

// An older client lets the checkout choose the repository. Keep the
// actual account with this request, including its eventual queued reply.
tokio::task_local! {
    pub(crate) static OPEN_ACCOUNT: Arc<std::sync::OnceLock<ForgeAccount>>;
}

/// One watched PR's last observed checks and its own poll schedule.
///
/// Each watch keeps its own backoff (ADR-123): a PR whose reads fail waits
/// longer, without slowing the others down.
#[derive(Clone, Debug)]
struct WatchState {
    signature: Option<String>,
    /// When a client last read this PR (its page, checks or comments).
    read_at: Instant,
    /// Checks were still running at the last read or poll.
    pending: bool,
    pending_head: Option<(String, Instant)>,
    /// The PR was merged or closed when last read: its checks no longer
    /// change, so it is not polled. A later read that finds it open again
    /// (a reopened PR) clears it.
    ended: bool,
    /// Polls that failed in a row.
    failures: u32,
    /// When this watch is next due.
    next_poll: Instant,
    /// When it was last polled.
    last_poll: Option<Instant>,
    /// Connections listening for this PR's checks: each read it recently
    /// and still receives the pushed updates.
    readers: std::collections::HashSet<u64>,
}

impl WatchState {
    fn new(now: Instant) -> Self {
        Self {
            signature: None,
            read_at: now,
            pending: false,
            pending_head: None,
            ended: false,
            failures: 0,
            next_poll: now,
            last_poll: None,
            readers: std::collections::HashSet::new(),
        }
    }

    /// Whether the last read is old enough that, with nobody listening, the
    /// watch would be over.
    fn past_ttl(&self, now: Instant) -> bool {
        let idle = now.saturating_duration_since(self.read_at);
        idle >= WATCH_MAX_TTL || (idle >= WATCH_IDLE_TTL && !self.pending)
    }

    /// Whether polling this PR helps no one any more: nobody listens for it
    /// and its time to live passed.
    fn expired(&self, now: Instant) -> bool {
        self.readers.is_empty() && self.past_ttl(now)
    }

    /// Whether this watch is due for a poll at `now`. A listened watch past
    /// its time to live is polled at the slow [`LISTENED_POLL`] pace.
    fn due(&self, now: Instant) -> bool {
        if self.ended || self.next_poll > now {
            return false;
        }
        !self.past_ttl(now)
            || self
                .last_poll
                .is_none_or(|last| now.saturating_duration_since(last) >= LISTENED_POLL)
    }

    fn observed(&mut self, checks: &ForgeChecks, now: Instant) {
        self.pending = checks.pending > 0;
        self.pending_head = (checks.state == rein_protocol::ForgeChecksState::Pending
            && checks.failed == 0
            && !checks.head_sha.is_empty()
            && checks.checks.iter().any(|job| {
                job.expected != Some(true)
                    && matches!(
                        job.status,
                        rein_protocol::ForgeCheckStatus::Queued
                            | rein_protocol::ForgeCheckStatus::InProgress
                    )
            }))
        .then(|| (checks.head_sha.clone(), now));
    }

    /// Records a successful poll; returns whether the checks changed.
    fn polled(&mut self, now: Instant, base: Duration, checks: &ForgeChecks) -> bool {
        let signature = checks_signature(checks);
        let changed = self.signature.as_deref() != Some(signature.as_str());
        self.signature = Some(signature);
        self.observed(checks, now);
        self.failures = 0;
        self.next_poll = now + base;
        self.last_poll = Some(now);
        changed
    }

    /// Records a failed poll: this watch alone waits twice as long.
    fn failed(&mut self, now: Instant, base: Duration) {
        self.failures = self.failures.saturating_add(1);
        let factor = 1u32 << self.failures.min(16);
        let delay = base
            .saturating_mul(factor)
            .min(Duration::from_secs(MAX_BACKOFF_SECS));
        self.next_poll = now + delay;
        self.last_poll = Some(now);
    }
}

/// Drops the expired watches and returns the ones due for a poll.
///
/// `live` is the set of connections still listening; a reader that left no
/// longer keeps a watch.
fn take_due(
    watches: &mut HashMap<WatchKey, WatchState>,
    now: Instant,
    live: &std::collections::HashSet<u64>,
) -> Vec<WatchKey> {
    watches.retain(|_, state| {
        state.readers.retain(|reader| live.contains(reader));
        !state.expired(now)
    });
    watches
        .iter()
        .filter(|(_, state)| state.due(now))
        .map(|(key, _)| key.clone())
        .collect()
}

/// The connections receiving pushed checks updates, and the PRs each read
/// most recently.
#[derive(Default)]
struct Listeners {
    live: std::collections::HashSet<u64>,
    recent: HashMap<u64, std::collections::VecDeque<WatchKey>>,
}

/// Held by one connection's checks-update forwarder; dropping it (the
/// connection closed) stops that connection keeping PR watches alive.
#[must_use = "the connection stops listening when this is dropped"]
pub struct ForgeListener {
    service: std::sync::Weak<ForgeService>,
    id: u64,
}

impl Drop for ForgeListener {
    fn drop(&mut self) {
        if let Some(service) = self.service.upgrade() {
            let mut listeners = service
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            listeners.live.remove(&self.id);
            listeners.recent.remove(&self.id);
        }
    }
}

/// A device authorization the daemon is holding between polls.
struct DeviceFlowState {
    device_code: String,
    base_url: String,
    expires_at: chrono::DateTime<Utc>,
    interval: u64,
}

/// The daemon's forge service.
pub struct ForgeService {
    accounts_path: PathBuf,
    /// The public hosts and those `forge-hosts.json` names. Use
    /// [`Self::hosts`], which adds the connected servers.
    configured_hosts: ForgeHosts,
    /// SSH hosts of connected Bitbucket Data Center servers.
    ssh_hosts: data_center::SshHosts,
    /// TanStack Source, a private beta, is turned on.
    tanstack_source: bool,
    tokens: SecretStore,
    accounts: Arc<RwLock<Vec<ForgeAccount>>>,
    clients: RwLock<HashMap<String, Arc<dyn Forge>>>,
    audit: ForgeAudit,
    updates: broadcast::Sender<ForgeChecksUpdate>,
    watches: RwLock<HashMap<WatchKey, WatchState>>,
    /// Connections listening for checks updates (ADR-123). Lock order:
    /// `listeners` before `watches`.
    listeners: Mutex<Listeners>,
    poller: Mutex<Option<JoinHandle<()>>>,
    /// Device authorizations in flight, keyed by the id handed to the client.
    flows: Mutex<HashMap<String, DeviceFlowState>>,
    /// Repository write ownership, keyed by forge and repository, cached for
    /// [`WRITE_OWNERSHIP_TTL`] because every issue read and write asks.
    owned_repos: Mutex<HashMap<String, (bool, std::time::Instant)>>,
    /// What the forge said about a repository (default branch, fork parent),
    /// kept for the session: the git button asks on every forge refresh, and
    /// a fork's parent does not change under a running daemon.
    repo_infos: Mutex<HashMap<(String, String), rein_protocol::ForgeRepoInfo>>,
    /// The person's named issue filters.
    issue_filters: IssueFilterStore,
    /// CI artifacts opened last.
    artifacts: artifacts::ArtifactCache,
    requests_per_minute: u32,
    /// When each CLI-imported account last re-read its token.
    reimports: Mutex<HashMap<String, Instant>>,
    /// Reads a token from a forge's CLI; a test stands in for the CLIs.
    cli_importer: RwLock<CliImporter>,
}

/// Reads the token a credential CLI holds for an account's base URL.
///
/// The real one ([`read_cli_token`]) pins the CLI to the account's https host;
/// a test hands in its own.
pub(crate) type CliImporter = Arc<
    dyn Fn(
            ForgeCredentialSource,
            String,
        ) -> futures::future::BoxFuture<'static, Result<String, ForgeError>>
        + Send
        + Sync,
>;

/// Reads the token a forge's CLI holds for `base_url`'s host.
///
/// The host is always named, the cloud host included, and only an https base
/// is accepted ([`auth::cli_host`]), so a CLI default (`GH_HOST`,
/// `GITLAB_HOST`) can never hand over another instance's credential.
fn read_cli_token(
    source: ForgeCredentialSource,
    base_url: String,
) -> futures::future::BoxFuture<'static, Result<String, ForgeError>> {
    Box::pin(async move {
        let host = auth::cli_host(&base_url)?;
        match source {
            ForgeCredentialSource::GhCli => auth::import_gh_token(&host).await,
            ForgeCredentialSource::GlabCli => auth::import_glab_token(&host).await,
            ForgeCredentialSource::CafeCli => auth::import_cafe_token(&host).await,
            ForgeCredentialSource::SrcCli => auth::import_src_token(&host).await,
            other => Err(ForgeError::Unsupported(format!(
                "{} is not a CLI credential",
                other.label()
            ))),
        }
    })
}

/// Whether an environment variable's value turns something on.
fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true")
    })
}

/// What re-reading a CLI-imported account's token came to.
#[derive(Debug, PartialEq, Eq)]
enum CliRefresh {
    /// The CLI holds a new token for the same user; the client was swapped.
    Replaced,
    /// Not a CLI account, re-read too recently, or the CLI gave no usable
    /// token: the person signs in with the CLI again.
    NotRefreshed,
    /// The CLI holds the same token the forge just refused.
    Unchanged,
    /// The CLI is signed in as someone else now; nothing was replaced.
    OtherUser {
        /// Who the CLI's token belongs to.
        login: String,
        /// Who the account belongs to.
        account: String,
    },
}

impl ForgeService {
    /// Opens the service, reading accounts and host mappings from `data_dir`.
    pub fn open(data_dir: &Path) -> Result<Arc<Self>, ForgeServiceError> {
        let tanstack_source = is_on(std::env::var(TANSTACK_SOURCE_ENV).ok().as_deref());
        Self::open_with(data_dir, tanstack_source)
    }

    /// [`Self::open`] with the TanStack Source beta on or off.
    fn open_with(data_dir: &Path, tanstack_source: bool) -> Result<Arc<Self>, ForgeServiceError> {
        create_private_dir(data_dir)
            .map_err(|error| ForgeServiceError::Local(format!("prepare data dir: {error}")))?;
        let mut configured_hosts = ForgeHosts::load(&data_dir.join(HOSTS_FILE))?;
        if tanstack_source {
            configured_hosts.insert_tanstack_source();
        } else {
            configured_hosts.remove_kind(ForgeKind::TanStackSource);
        }
        let accounts = load_accounts(&data_dir.join(ACCOUNTS_FILE))?;
        let (updates, _) = broadcast::channel(64);
        let requests_per_minute = std::env::var("REIN_FORGE_RPM")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(rein_forge::DEFAULT_REQUESTS_PER_MINUTE);
        let service = Arc::new(Self {
            accounts_path: data_dir.join(ACCOUNTS_FILE),
            configured_hosts,
            ssh_hosts: data_center::SshHosts::open(data_dir),
            tanstack_source,
            tokens: SecretStore::new(data_dir, KEYCHAIN_SERVICE, "forge-token-"),
            accounts: Arc::new(RwLock::new(accounts)),
            clients: RwLock::new(HashMap::new()),
            audit: ForgeAudit::new(data_dir),
            updates,
            watches: RwLock::new(HashMap::new()),
            listeners: Mutex::new(Listeners::default()),
            poller: Mutex::new(None),
            flows: Mutex::new(HashMap::new()),
            owned_repos: Mutex::new(HashMap::new()),
            repo_infos: Mutex::new(HashMap::new()),
            issue_filters: IssueFilterStore::open(data_dir),
            artifacts: artifacts::ArtifactCache::default(),
            requests_per_minute,
            reimports: Mutex::new(HashMap::new()),
            cli_importer: RwLock::new(Arc::new(read_cli_token)),
        });
        service.start_poller();
        Ok(service)
    }

    /// Subscribes to watched-PR checks updates.
    pub fn subscribe(&self) -> broadcast::Receiver<ForgeChecksUpdate> {
        self.updates.subscribe()
    }

    /// Stops the background poller.
    pub fn shutdown(&self) {
        if let Ok(mut poller) = self.poller.lock()
            && let Some(handle) = poller.take()
        {
            handle.abort();
        }
    }

    /// Configured accounts plus one capability row per forge.
    ///
    /// Linear is not a forge and is reported separately by the response, so
    /// older clients keep reading a list that only ever names forges.
    pub fn list_accounts(&self) -> (Vec<ForgeAccount>, Vec<ForgeCapabilityEntry>) {
        let accounts = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        (
            accounts,
            rein_forge::capability_entries(self.tanstack_source),
        )
    }

    /// Refuses a forge this daemon does not offer.
    ///
    /// An account added while the beta was on stays listed, so it can be
    /// removed, but nothing is sent for it.
    fn check_offered(&self, forge: ForgeKind) -> Result<(), ForgeError> {
        if forge == ForgeKind::TanStackSource && !self.tanstack_source {
            return Err(ForgeError::Unsupported(format!(
                "TanStack Source is a private beta and is turned off; start the daemon with \
                 {TANSTACK_SOURCE_ENV}=1 to use it"
            )));
        }
        Ok(())
    }

    /// Validates a token with the forge, then stores the account.
    pub async fn add_account(
        &self,
        forge: ForgeKind,
        base_url: &str,
        token: &str,
        username: Option<String>,
        source: ForgeCredentialSource,
        repository: Option<ForgeRepoRef>,
    ) -> Result<ForgeAccount, ForgeServiceError> {
        self.check_offered(forge)?;
        if forge == ForgeKind::CursorOrigin {
            return Err(ForgeError::Unsupported(
                "Cursor Origin takes no token here: its logins are bound to its own CLI. Run \
                 `origin auth login` on this computer, then connect the Origin CLI"
                    .into(),
            )
            .into());
        }
        let token = token.trim();
        if token.is_empty() {
            return Err(ForgeError::InvalidRequest("the token is empty".into()).into());
        }
        let base_url = validate_cloud_base_url(forge, base_url)
            .and_then(|()| validate_base_url_for(forge, base_url))?;
        let account_id = format!("acct_{}", uuid::Uuid::now_v7().simple());
        let username = username
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        // Bitbucket's auth scheme is decided once, here, and recorded so a
        // restart does not turn a Bearer token into a Basic credential.
        let (source, username) = bitbucket_auth_source(forge, source, username);
        let account = ForgeAccount {
            account_id: account_id.clone(),
            forge,
            base_url,
            username,
            display_name: None,
            scopes: Vec::new(),
            source,
            created_at: Utc::now(),
        };

        // Validate before storing anything so a typo never leaves a dead
        // credential behind.
        let client = client_for_with_budget(&account, token, self.requests_per_minute)?;
        self.finish_add_account(account, token, client, repository.as_ref())
            .await
    }

    /// Validates and stores an account whose client is already built.
    ///
    /// Split from [`Self::add_account`] so a test can point a real client at a
    /// local server and exercise the repository hint without a cloud URL.
    async fn finish_add_account(
        &self,
        mut account: ForgeAccount,
        token: &str,
        client: Arc<dyn Forge>,
        repository: Option<&ForgeRepoRef>,
    ) -> Result<ForgeAccount, ForgeServiceError> {
        // A repository, project or workspace access token for Bitbucket Cloud
        // cannot read `/user` or `/user/workspaces`, so the daemon proves it
        // against the repository the form detected instead.
        let viewer: ForgeViewer = client.viewer_for(repository).await?;
        // Bitbucket keeps the username the user supplied for an API token
        // (Basic needs the Atlassian account email). An access token must not
        // carry one: a username would make the client send Basic instead of
        // Bearer.
        let keep_bitbucket_username = account.forge == ForgeKind::Bitbucket
            && matches!(
                account.source,
                ForgeCredentialSource::BitbucketApiToken
                    | ForgeCredentialSource::BitbucketAccessToken
            );
        if !keep_bitbucket_username {
            account.username = Some(viewer.login.clone());
        }
        account.display_name = viewer.display_name;
        account.scopes = viewer.scopes;

        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        if account.source.stores_token() {
            self.tokens.save(&account.account_id, token)?;
        }
        if let Err(error) = self.insert_account(account.clone()) {
            if account.source.stores_token() {
                self.tokens.remove(&account.account_id);
            }
            return Err(error);
        }
        // A server that does not say is still recognised by its web host.
        let ssh = client.ssh_host().await;
        let _current = self.current_account(&account)?;
        match ssh {
            Ok(host) => self.ssh_hosts.set(&account.account_id, host),
            Err(error) => {
                tracing::debug!(%error, account = account.account_id, "no SSH host learned");
            }
        }
        self.clients
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(account.account_id.clone(), client);
        self.audit.record(
            "account.added",
            &account.account_id,
            &ForgeRepoRef {
                forge: account.forge,
                base_url: account.base_url.clone(),
                owner: String::new(),
                repo: String::new(),
            },
            0,
            json!({"source": account.source.label(), "username": account.username}),
        );
        Ok(account)
    }

    /// Starts a GitHub device authorization.
    ///
    /// The device code stays in the daemon; the client only receives the flow
    /// id, the short code and the verification URL.
    pub async fn start_device_flow(
        &self,
        base_url: Option<String>,
    ) -> Result<ForgeDeviceFlow, ForgeServiceError> {
        let client_id = auth::github_client_id().ok_or_else(|| {
            ForgeError::NotConfigured(format!(
                "set {} before starting the daemon to use GitHub sign-in",
                auth::GITHUB_CLIENT_ID_ENV
            ))
        })?;
        let base_url = validate_base_url(base_url.as_deref().unwrap_or("https://github.com"))?;
        if !base_url.eq_ignore_ascii_case("https://github.com") {
            return Err(ForgeError::Unsupported(format!(
                "the device flow is only available on github.com, not {base_url}"
            ))
            .into());
        }
        let start = auth::start_github_device_flow(&client_id, auth::GITHUB_DEVICE_SCOPES).await?;
        crate::server::check_effect().map_err(|e| ForgeError::Conflict(e.message))?;
        let flow_id = format!("flow_{}", uuid::Uuid::now_v7().simple());
        let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
        self.flows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                flow_id.clone(),
                DeviceFlowState {
                    device_code: start.device_code,
                    base_url,
                    expires_at,
                    interval: start.interval,
                },
            );
        Ok(ForgeDeviceFlow {
            flow_id,
            user_code: start.user_code,
            verification_uri: start.verification_uri,
            expires_in: start.expires_in,
            interval: start.interval,
        })
    }

    /// Polls one device authorization and stores the account when approved.
    pub async fn poll_device_flow(
        &self,
        flow_id: &str,
    ) -> Result<ForgeDeviceFlowStatus, ForgeServiceError> {
        let client_id = auth::github_client_id().ok_or_else(|| {
            ForgeError::NotConfigured(format!(
                "set {} before starting the daemon to use GitHub sign-in",
                auth::GITHUB_CLIENT_ID_ENV
            ))
        })?;
        let (device_code, base_url, expires_at, interval) = {
            let flows = self
                .flows
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let flow = flows.get(flow_id).ok_or_else(|| {
                ForgeError::NotFound("this device authorization is no longer active".into())
            })?;
            (
                flow.device_code.clone(),
                flow.base_url.clone(),
                flow.expires_at,
                flow.interval,
            )
        };
        if Utc::now() >= expires_at {
            self.forget_flow(flow_id);
            return Ok(ForgeDeviceFlowStatus::Expired);
        }
        let outcome = auth::poll_github_device_once(&client_id, &device_code).await?;
        match outcome {
            auth::DevicePoll::Pending { .. } => Ok(ForgeDeviceFlowStatus::Pending { interval }),
            auth::DevicePoll::SlowDown { interval } => {
                if let Some(flow) = self
                    .flows
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get_mut(flow_id)
                {
                    flow.interval = interval;
                }
                Ok(ForgeDeviceFlowStatus::SlowDown { interval })
            }
            auth::DevicePoll::Authorized(token) => {
                let account = self
                    .add_account(
                        ForgeKind::GitHub,
                        &base_url,
                        &token.access_token,
                        None,
                        ForgeCredentialSource::OAuthDevice,
                        None,
                    )
                    .await?;
                self.forget_flow(flow_id);
                Ok(ForgeDeviceFlowStatus::Complete { account })
            }
            auth::DevicePoll::Expired => {
                self.forget_flow(flow_id);
                Ok(ForgeDeviceFlowStatus::Expired)
            }
            auth::DevicePoll::Denied { message } => {
                self.forget_flow(flow_id);
                Ok(ForgeDeviceFlowStatus::Denied { message })
            }
        }
    }

    /// Connects through a login the user already has in a forge's own CLI.
    pub async fn import_cli_account(
        &self,
        forge: ForgeKind,
        base_url: Option<String>,
    ) -> Result<ForgeAccount, ForgeServiceError> {
        self.check_offered(forge)?;
        if forge == ForgeKind::CursorOrigin {
            return self.connect_origin_cli().await;
        }
        let (source, default_base) = match forge {
            ForgeKind::GitHub => (ForgeCredentialSource::GhCli, "https://github.com"),
            ForgeKind::GitLab => (ForgeCredentialSource::GlabCli, "https://gitlab.com"),
            ForgeKind::GitCafe => (ForgeCredentialSource::CafeCli, "https://git.cafe"),
            ForgeKind::TanStackSource => {
                (ForgeCredentialSource::SrcCli, "https://source.tanstack.com")
            }
            other => {
                return Err(ForgeError::Unsupported(format!(
                    "{} has no CLI to import from; add a personal access token",
                    other.display_name()
                ))
                .into());
            }
        };
        let base_url = base_url.as_deref().unwrap_or(default_base);
        // Checked before the CLI runs, so it is never asked about another host.
        let base_url =
            validate_cloud_base_url(forge, base_url).and_then(|()| validate_base_url(base_url))?;
        let token = self.read_cli(source, &base_url).await?;
        self.add_account(forge, &base_url, &token, None, source, None)
            .await
    }

    /// Connects the account the `origin` CLI is signed in as.
    ///
    /// The CLI's login serves the whole computer, so there is one account for
    /// it: connecting again after signing in as someone else needs the old
    /// one removed first.
    async fn connect_origin_cli(&self) -> Result<ForgeAccount, ForgeServiceError> {
        let connected = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|account| account.forge == ForgeKind::CursorOrigin)
            .cloned();
        if let Some(connected) = connected {
            return Err(ForgeError::Conflict(format!(
                "Cursor Origin is already connected as {}; remove that account to connect another",
                connected.username.as_deref().unwrap_or("another account")
            ))
            .into());
        }
        let mut account = ForgeAccount {
            account_id: format!("acct_{}", uuid::Uuid::now_v7().simple()),
            forge: ForgeKind::CursorOrigin,
            base_url: rein_forge::CURSOR_ORIGIN_BASE_URL.into(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::OriginCli,
            created_at: Utc::now(),
        };
        let unnamed = client_for_with_budget(&account, "", self.requests_per_minute)?;
        account.username = Some(unnamed.viewer().await?.login);
        // The stored client knows who it acts as, and stops if that changes.
        let client = client_for_with_budget(&account, "", self.requests_per_minute)?;
        self.finish_add_account(account, "", client, None).await
    }

    /// Runs the CLI importer.
    async fn read_cli(
        &self,
        source: ForgeCredentialSource,
        base_url: &str,
    ) -> Result<String, ForgeError> {
        let importer = Arc::clone(
            &self
                .cli_importer
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        importer(source, base_url.to_owned()).await
    }

    /// Replaces the CLI importer, for tests.
    #[cfg(test)]
    pub(crate) fn set_cli_importer(&self, importer: CliImporter) {
        *self
            .cli_importer
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = importer;
    }

    /// Reads the token again from the CLI an account was imported from, and
    /// swaps the account's client when the CLI now holds a different token
    /// for the same user.
    ///
    /// glab's OAuth tokens expire after about two hours and glab refreshes
    /// them itself; the copy rein imported does not. Only accounts the user
    /// imported from such a CLI are refreshed, at most once per
    /// [`CLI_REIMPORT_INTERVAL`], and the CLI is bounded by
    /// [`auth::CLI_IMPORT_TIMEOUT`]. The candidate token must belong to the
    /// account's own user: a CLI that was switched to another account never
    /// makes this account act as someone else.
    async fn reimport_cli_token(&self, account_id: &str) -> CliRefresh {
        let Some(account) = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|account| account.account_id == account_id)
            .cloned()
        else {
            return CliRefresh::NotRefreshed;
        };
        if !matches!(
            account.source,
            ForgeCredentialSource::GhCli
                | ForgeCredentialSource::GlabCli
                | ForgeCredentialSource::CafeCli
                | ForgeCredentialSource::SrcCli
        ) {
            return CliRefresh::NotRefreshed;
        }
        {
            let mut attempts = self
                .reimports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if attempts
                .get(account_id)
                .is_some_and(|at| at.elapsed() < CLI_REIMPORT_INTERVAL)
            {
                return CliRefresh::NotRefreshed;
            }
            attempts.insert(account_id.to_owned(), Instant::now());
        }
        let token = match self.read_cli(account.source, &account.base_url).await {
            Ok(token) => token,
            Err(error) => {
                // The importer's errors never carry what the CLI printed.
                tracing::debug!(%error, account = account_id, "CLI token re-import failed");
                return CliRefresh::NotRefreshed;
            }
        };
        if self.tokens.load(account_id).ok().flatten().as_deref() == Some(token.as_str()) {
            return CliRefresh::Unchanged;
        }
        let Ok(client) = client_for_with_budget(&account, &token, self.requests_per_minute) else {
            return CliRefresh::NotRefreshed;
        };
        // The candidate is checked against the account's own user before it
        // replaces anything.
        let Some(expected) = account.username.clone() else {
            return CliRefresh::NotRefreshed;
        };
        let viewer = match client.viewer_for(None).await {
            Ok(viewer) => viewer,
            Err(error) => {
                tracing::debug!(%error, account = account_id, "re-imported token was refused");
                return CliRefresh::NotRefreshed;
            }
        };
        if !viewer.login.eq_ignore_ascii_case(&expected) {
            return CliRefresh::OtherUser {
                login: viewer.login,
                account: expected,
            };
        }
        let Ok(_current) = self.current_account(&account) else {
            return CliRefresh::NotRefreshed;
        };
        if self.tokens.save(account_id, &token).is_err() {
            return CliRefresh::NotRefreshed;
        }
        self.clients
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(account_id.to_owned(), client);
        self.audit.record(
            "account.token_reimported",
            account_id,
            &ForgeRepoRef {
                forge: account.forge,
                base_url: account.base_url.clone(),
                owner: String::new(),
                repo: String::new(),
            },
            0,
            json!({"source": account.source.label()}),
        );
        CliRefresh::Replaced
    }

    /// Runs one forge call with the repository's client. When the forge
    /// rejects the token of an account imported from its CLI, the
    /// token is read from the CLI again and the call is retried once with the
    /// new one (a `401` means the forge did nothing).
    async fn with_client<T, F, Fut>(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        call: F,
    ) -> Result<(String, T), ForgeServiceError>
    where
        F: Fn(Arc<dyn Forge>) -> Fut,
        Fut: std::future::Future<Output = Result<T, ForgeError>>,
    {
        let generation = self.account_for(account_id, repo)?;
        let account = generation.account_id.clone();
        let client = self.client(&generation)?;
        let result =
            crate::server::checked_task(Some(self.open_permission(&generation)), call(client))
                .await;
        drop(self.current_account(&generation)?);
        match result {
            Err(ForgeError::Unauthorized { forge, message }) => {
                let message = match self.reimport_cli_token(&account).await {
                    CliRefresh::Replaced => {
                        let client = self.client(&generation)?;
                        let value = crate::server::checked_task(
                            Some(self.open_permission(&generation)),
                            call(client),
                        )
                        .await?;
                        drop(self.current_account(&generation)?);
                        return Ok((account, value));
                    }
                    CliRefresh::OtherUser {
                        login,
                        account: expected,
                    } => format!(
                        "{message}; the CLI is now signed in as {login}, not {expected}: sign \
                         in as {expected} again, or add {login} as its own account"
                    ),
                    CliRefresh::Unchanged | CliRefresh::NotRefreshed => {
                        self.cli_login_hint(&account, message)
                    }
                };
                Err(ForgeError::Unauthorized { forge, message }.into())
            }
            result => Ok((account, result?)),
        }
    }

    /// Adds "log in with the CLI again" to a rejected token's message for an
    /// account imported from one.
    fn cli_login_hint(&self, account_id: &str, message: String) -> String {
        let source = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|account| account.account_id == account_id)
            .map(|account| account.source);
        match source {
            Some(ForgeCredentialSource::GhCli) => {
                format!("{message}; run `gh auth login`, then try again")
            }
            Some(ForgeCredentialSource::GlabCli) => {
                format!("{message}; run `glab auth login`, then try again")
            }
            Some(ForgeCredentialSource::CafeCli) => {
                format!("{message}; run `cafe auth login`, then try again")
            }
            Some(ForgeCredentialSource::SrcCli) => {
                format!("{message}; run `src auth login --web`, then try again")
            }
            _ => message,
        }
    }

    fn forget_flow(&self, flow_id: &str) {
        self.flows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(flow_id);
    }

    /// Removes an account and its token.
    pub fn remove_account(&self, account_id: &str) -> Result<(), ForgeServiceError> {
        self.remove_account_with(account_id, || self.tokens.remove(account_id))
    }

    fn remove_account_with(
        &self,
        account_id: &str,
        delete_token: impl FnOnce(),
    ) -> Result<(), ForgeServiceError> {
        let mut accounts = self.accounts.write().unwrap_or_else(|e| e.into_inner());
        let removed = {
            let position = accounts
                .iter()
                .position(|account| account.account_id == account_id)
                .ok_or_else(|| ForgeError::NotFound(format!("no forge account {account_id}")))?;
            let removed = accounts.remove(position);
            if let Err(error) = save_accounts(&self.accounts_path, &accounts) {
                accounts.insert(position, removed);
                return Err(error);
            }
            removed
        };
        self.clients
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(account_id);
        // Its PRs can no longer be read, so they are no longer polled.
        self.watches
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(watched_by, _, _), _| watched_by != account_id);
        self.ssh_hosts.set(account_id, None);
        self.repo_infos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _), _| id != account_id);
        self.reimports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account_id);
        drop(accounts);
        // New accounts get new ids. No reader can still acquire this
        // generation and the keychain must not hold up other accounts.
        if removed.source.stores_token() {
            delete_token();
        }
        self.audit.record(
            "account.removed",
            account_id,
            &ForgeRepoRef {
                forge: removed.forge,
                base_url: removed.base_url,
                owner: String::new(),
                repo: String::new(),
            },
            0,
            json!({}),
        );
        Ok(())
    }

    /// For callers on the async runtime.
    pub async fn detect_repo_async(
        &self,
        workspace: &str,
    ) -> Result<Vec<ForgeRemote>, ForgeServiceError> {
        let folder = PathBuf::from(workspace);
        let hosts = self.hosts();
        tokio::task::spawn_blocking(move || detect_repos(&folder, &hosts))
            .await
            .map_err(|error| ForgeServiceError::Local(error.to_string()))?
            .map_err(Into::into)
    }

    /// Detects forge remotes in a workspace.
    pub fn detect_repo(&self, workspace: &str) -> Result<Vec<ForgeRemote>, ForgeServiceError> {
        Ok(detect_repos(Path::new(workspace), &self.hosts())?)
    }

    /// Whether `repo` is the repository a local project designates for writes.
    ///
    /// The PR features read the first detected remote (`origin`, or the first
    /// forge remote when a checkout has no origin). That remote, and only
    /// that one, is the project's repository: a fork whose `origin` is the
    /// fork and whose `upstream` is the parent must never let an issue write
    /// reach the parent. The git scan runs off the async runtime, and the
    /// answer is cached briefly because every issue read asks.
    ///
    /// Writes use [`Self::repo_is_designated_fresh`] instead: a cached
    /// positive would keep accepting writes after the project was removed or
    /// its `origin` became a fork.
    pub async fn repo_is_designated(
        &self,
        projects: &[rein_protocol::Project],
        repo: &ForgeRepoRef,
    ) -> bool {
        let key = format!(
            "{:?}|{}|{}/{}",
            repo.forge, repo.base_url, repo.owner, repo.repo
        );
        if let Ok(cache) = self.owned_repos.lock()
            && let Some((owned, at)) = cache.get(&key)
            && at.elapsed() < WRITE_OWNERSHIP_TTL
        {
            return *owned;
        }
        let owned = self.scan_designated(projects, repo).await;
        if let Ok(mut cache) = self.owned_repos.lock() {
            cache.insert(key, (owned, std::time::Instant::now()));
        }
        owned
    }

    /// The same ownership answer, read from the checkouts again.
    ///
    /// Every issue write asks this so a project removal or a changed `origin`
    /// takes effect on the next write, not after the read cache expires.
    pub async fn repo_is_designated_fresh(
        &self,
        projects: &[rein_protocol::Project],
        repo: &ForgeRepoRef,
    ) -> bool {
        self.scan_designated(projects, repo).await
    }

    /// Scans each project's first remote off the async runtime.
    async fn scan_designated(
        &self,
        projects: &[rein_protocol::Project],
        repo: &ForgeRepoRef,
    ) -> bool {
        let paths = projects
            .iter()
            .map(|project| project.path.clone())
            .collect::<Vec<_>>();
        let hosts = self.hosts();
        let target = repo.clone();
        tokio::task::spawn_blocking(move || {
            paths.iter().any(|path| {
                detect_repos(Path::new(path), &hosts)
                    .ok()
                    .and_then(|remotes| remotes.into_iter().next())
                    .is_some_and(|remote| remote.repo == target)
            })
        })
        .await
        .unwrap_or(false)
    }

    /// What the forge says about one repository: its default branch and,
    /// for a fork, its parent. A successful answer is kept for the session.
    pub async fn repo_info(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<rein_protocol::ForgeRepoInfo, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        if let Some(known) = self.cached_repo_info(&generation, repo)? {
            return Ok(known);
        }
        let (_, info) = self
            .with_client(Some(&generation.account_id), repo, |client| async move {
                client.repo_info(repo).await
            })
            .await?;
        self.store_repo_info(&generation, repo, info)
    }

    fn store_repo_info(
        &self,
        generation: &ForgeAccount,
        repo: &ForgeRepoRef,
        info: rein_protocol::ForgeRepoInfo,
    ) -> Result<rein_protocol::ForgeRepoInfo, ForgeServiceError> {
        let _current = self.current_account(generation)?;
        if let Ok(mut cache) = self.repo_infos.lock() {
            cache.insert(
                (generation.account_id.clone(), repo_info_key(repo)),
                info.clone(),
            );
        }
        Ok(info)
    }

    fn cached_repo_info(
        &self,
        generation: &ForgeAccount,
        repo: &ForgeRepoRef,
    ) -> Result<Option<rein_protocol::ForgeRepoInfo>, ForgeServiceError> {
        let _current = self.current_account(generation)?;
        Ok(self.repo_infos.lock().ok().and_then(|cache| {
            cache
                .get(&(generation.account_id.clone(), repo_info_key(repo)))
                .cloned()
        }))
    }

    /// Lists PRs for one repository.
    pub async fn list_prs(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        filter: &ForgePrFilter,
        page: u32,
    ) -> Result<PrPage, ForgeServiceError> {
        let (_account, page) = self
            .with_client(account_id, repo, |client| async move {
                client.list_prs(repo, filter, page.max(1)).await
            })
            .await?;
        Ok(page)
    }

    /// Fetches one PR and starts watching its checks.
    pub async fn get_pr(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        self.get_pr_inner(account_id, repo, number, true).await
    }

    /// Fetches one PR without enrolling it in the checks poller.
    ///
    /// The PR watch reads every two minutes on its own and must not leave the
    /// PR in the 30-second checks poll set. A client surface (the PR page)
    /// still uses [`Self::get_pr`], so its registration is untouched.
    pub async fn get_pr_quiet(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        self.get_pr_inner(account_id, repo, number, false).await
    }

    async fn get_pr_inner(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        register: bool,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        // Quiet means "not enrolled in the checks poller", not "background":
        // a manual link and a watch's first read are someone's own request.
        // The scheduled callers mark themselves (`rein_forge::background`).
        let generation = self.account_for(account_id, repo)?;
        let (account, pr) = self
            .with_client(account_id, repo, |client| async move {
                client.get_pr(repo, number).await
            })
            .await?;
        let _current = self.current_account(&generation)?;
        if register {
            self.watch(&account, repo, number);
            self.note_pr_state(&account, repo, number, pr.summary.state);
        }
        Ok(pr)
    }

    /// The account id a repository resolves to, for callers that store it.
    pub fn resolve_account_id(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<String, ForgeServiceError> {
        self.resolve_client(account_id, repo)
            .map(|(account_id, _client)| account_id)
    }

    /// Fetches one page of a PR diff.
    pub async fn get_diff(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        page: u32,
        per_page: Option<u32>,
    ) -> Result<ForgeDiffPage, ForgeServiceError> {
        let per_page = per_page.unwrap_or(30).clamp(1, 100);
        let (_account, diff) = self
            .with_client(account_id, repo, |client| async move {
                client.get_diff(repo, number, page.max(1), per_page).await
            })
            .await?;
        Ok(diff)
    }

    /// Fetches comments, review threads and reviews.
    pub async fn list_comments(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeCommentPage, ForgeServiceError> {
        self.list_comments_inner(account_id, repo, number, true)
            .await
    }

    /// Fetches comments without enrolling the PR in the checks poller.
    pub async fn list_comments_quiet(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeCommentPage, ForgeServiceError> {
        self.list_comments_inner(account_id, repo, number, false)
            .await
    }

    async fn list_comments_inner(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        register: bool,
    ) -> Result<ForgeCommentPage, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let (account, page) = self
            .with_client(account_id, repo, |client| async move {
                client.list_comments(repo, number).await
            })
            .await?;
        let _current = self.current_account(&generation)?;
        if register {
            self.watch(&account, repo, number);
        }
        Ok(page)
    }

    /// Fetches the head commit's checks and starts watching them.
    pub async fn list_checks(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeChecks, ForgeServiceError> {
        self.list_checks_inner(account_id, repo, number, true).await
    }

    /// Fetches checks without enrolling the PR in the checks poller.
    pub async fn list_checks_quiet(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeChecks, ForgeServiceError> {
        self.list_checks_inner(account_id, repo, number, false)
            .await
    }

    async fn list_checks_inner(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        register: bool,
    ) -> Result<ForgeChecks, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let (account, checks) = self
            .with_client(account_id, repo, |client| async move {
                client.list_checks(repo, number).await
            })
            .await?;
        let _current = self.current_account(&generation)?;
        if register {
            self.remember_checks(&account, repo, number, &checks);
        }
        Ok(checks)
    }

    pub(crate) async fn checked_commit_quiet(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(ForgeChecks, String), ForgeServiceError> {
        self.with_client(Some(account), repo, |client| async move {
            client.checked_commit(repo, number).await
        })
        .await
        .map(|(_, read)| read)
    }

    /// Reads what only a pull-request watch reports (held approvals, a branch
    /// that is behind, removal from a merge queue), without enrolling the PR
    /// in the checks poller.
    pub async fn watch_signals_quiet(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_forge::PrWatchSignals, ForgeServiceError> {
        let (_account, signals) = self
            .with_client(account_id, repo, |client| async move {
                client.watch_signals(repo, number).await
            })
            .await?;
        Ok(signals)
    }

    /// Lists a PR's commits, oldest first.
    pub async fn list_commits(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgeCommits, ForgeServiceError> {
        let (_account, commits) = self
            .with_client(account_id, repo, |client| async move {
                client.list_commits(repo, number).await
            })
            .await?;
        Ok(commits)
    }

    /// Re-runs a PR's failed checks and returns the refreshed checks.
    ///
    /// Forges without a re-run API answer `unsupported` with the reason the
    /// checks snapshot already carries.
    pub async fn rerun_checks(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeChecks, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let account = generation.account_id.clone();
        let client = self.client(&generation)?;
        let requested = client.rerun_failed_checks(repo, number).await?;
        self.audit.record(
            "checks.rerun",
            &account,
            repo,
            number,
            json!({"requested": requested}),
        );
        // The forge needs a moment to flip the runs back to queued; a fresh
        // read right away usually still shows the old result, so the caller
        // keeps polling through the normal checks watcher.
        drop(self.current_account(&generation)?);
        let checks = client.list_checks(repo, number).await?;
        let _current = self.current_account(&generation)?;
        self.remember_checks(&account, repo, number, &checks);
        Ok(checks)
    }

    /// What the account can do on a PR now (ADR-266).
    pub async fn pr_actions(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePrActions, ForgeServiceError> {
        let (_account, actions) = self
            .with_client(account_id, repo, |client| async move {
                client.pr_actions(repo, number).await
            })
            .await?;
        Ok(actions)
    }

    /// Takes one action on a PR whose head is still `head_sha` (ADR-266).
    ///
    /// Every attempt that reached a client is audited, also one the forge
    /// refused and one whose answer was lost.
    pub async fn act_on_pr(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        head_sha: &str,
        action: &ForgePrAction,
    ) -> Result<rein_forge::ActedPr, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        let account = generation.account_id.clone();
        let result = self
            .with_client(Some(&account), repo, |client| async move {
                rein_forge::act_on_pr(client.as_ref(), repo, number, head_sha, action).await
            })
            .await
            .map(|(_, acted)| acted);
        let (name, mut metadata) = audit_action(action);
        metadata["head"] = json!(head_sha);
        metadata["outcome"] = json!(action_outcome(&result));
        self.audit.record(name, &account, repo, number, metadata);
        let _current = self.current_account(&generation)?;
        if let Ok(rein_forge::ActedPr { pr: Some(pr), .. }) = &result {
            self.note_pr_state(&account, repo, number, pr.summary.state);
        }
        result
    }

    /// Reads what a thread that starts on a PR needs, and refuses a PR whose
    /// head is no longer `head_sha` or a project without a remote for it.
    pub async fn prepare_pr_start(
        &self,
        workspace: &str,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        head_sha: &str,
    ) -> Result<PrStart, ForgeServiceError> {
        rein_forge::validate_head(head_sha)?;
        let hosts = self.hosts();
        let folder = PathBuf::from(workspace);
        let remotes = tokio::task::spawn_blocking(move || detect_repos(&folder, &hosts))
            .await
            .map_err(|error| ForgeServiceError::Local(format!("read the remotes: {error}")))??;
        let remote = remotes
            .into_iter()
            .find(|remote| crate::git_actions::same_repo(&remote.repo, repo))
            .ok_or_else(|| {
                ForgeError::InvalidRequest(format!(
                    "this project has no remote for {}; start in a project that is a checkout of it",
                    repo.full_name()
                ))
            })?
            .remote;
        let generation = self.account_for(account_id, repo)?;
        // One read set, retried as a whole once if a CLI token was refreshed.
        let (account_id, (actions, pr, context)) = self
            .with_client(account_id, repo, |client| async move {
                let actions = client.pr_actions(repo, number).await?;
                rein_forge::same_head(Some(&actions.head_sha), head_sha)?;
                match actions.start.block {
                    None => {}
                    Some(rein_protocol::ForgeActionBlock::Unsupported) => {
                        return Err(ForgeError::Unsupported(format!(
                            "{} gives no access to a fork's commits; add the fork as a remote and check its branch out",
                            repo.forge.display_name()
                        )));
                    }
                    Some(_) => {
                        return Err(ForgeError::Conflict(
                            "this pull request is already merged".into(),
                        ));
                    }
                }
                let pr = client.get_pr(repo, number).await?;
                let threads = client.list_comments(repo, number).await?.threads;
                let checks = client.list_checks(repo, number).await?;
                let context = pr_context_for_agent(&pr, &threads, &checks);
                Ok((actions, pr, context))
            })
            .await?;
        let _current = self.current_account(&generation)?;
        let fork = actions.head_repo.is_some();
        let note = if fork { FORK_START_NOTE } else { PR_START_NOTE };
        Ok(PrStart {
            account_id,
            context: format!("{context}\n{note}\n"),
            base: PullRequestBase {
                number,
                remote,
                head_ref: rein_forge::pr_head_ref(repo.forge, number, &pr.summary.head_branch),
                commit: head_sha.to_owned(),
                fork,
            },
        })
    }

    /// Replies in a thread or posts a general comment.
    pub async fn reply(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: Option<&str>,
        comment_id: &str,
        body: &str,
    ) -> Result<ForgeReviewComment, ForgeServiceError> {
        let (account, client) = self.resolve_client(account_id, repo)?;
        let comment = client
            .reply(repo, number, thread_id, comment_id, body)
            .await?;
        self.audit.record(
            "comment.replied",
            &account,
            repo,
            number,
            json!({"thread": thread_id, "comment": comment_id, "chars": body.len()}),
        );
        Ok(comment)
    }

    /// Lists issues for one repository.
    pub async fn list_issues(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        filter: rein_protocol::ForgeIssueFilter,
        page: u32,
        query: Option<&str>,
    ) -> Result<rein_protocol::ForgeIssuePage, ForgeServiceError> {
        let filter = &filter;
        let (_account, issues) = self
            .with_client(account_id, repo, |client| async move {
                client.list_issues(repo, *filter, page.max(1), query).await
            })
            .await?;
        Ok(issues)
    }

    /// Reads one issue.
    pub async fn get_issue(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgeIssue, ForgeServiceError> {
        let (_account, issue) = self
            .with_client(account_id, repo, |client| async move {
                client.get_issue(repo, number).await
            })
            .await?;
        Ok(issue)
    }

    /// Reads one issue's comments.
    pub async fn list_issue_comments(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        cursor: Option<&str>,
    ) -> Result<rein_protocol::ForgeIssueCommentPage, ForgeServiceError> {
        let (_account, comments) = self
            .with_client(account_id, repo, |client| async move {
                client.list_issue_comments(repo, number, cursor).await
            })
            .await?;
        Ok(comments)
    }

    /// Posts a comment on an issue.
    pub async fn comment_issue(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<rein_protocol::ForgeIssueComment, ForgeServiceError> {
        let (account, client) = self.resolve_client(account_id, repo)?;
        let comment = client.comment_issue(repo, number, body).await?;
        self.audit.record(
            "issue.comment",
            &account,
            repo,
            number,
            json!({"chars": body.len()}),
        );
        Ok(comment)
    }

    /// Changes an issue's title, body, state, labels or assignees.
    pub async fn update_issue(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        update: &rein_protocol::ForgeIssueUpdate,
    ) -> Result<rein_protocol::ForgeIssue, ForgeServiceError> {
        let (account, client) = self.resolve_client(account_id, repo)?;
        if let Some(expect) = &update.expect {
            let now = client.get_issue(repo, number).await?;
            let labels: Vec<String> = now
                .summary
                .labels
                .iter()
                .map(|label| label.name.clone())
                .collect();
            refuse_newer(expect.changed(&now.summary.title, &now.body, &labels))?;
        }
        let issue = client.update_issue(repo, number, update).await?;
        self.audit.record(
            "issue.updated",
            &account,
            repo,
            number,
            json!({
                "title": update.title.is_some(),
                "body": update.body.is_some(),
                "state": update.state.map(|state| format!("{state:?}")),
                "labels": update.labels.as_ref().map(Vec::len),
                "assignees": update.assignees.as_ref().map(Vec::len),
            }),
        );
        Ok(issue)
    }

    /// Posts a general PR comment.
    pub async fn create_comment(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        body: &str,
    ) -> Result<ForgeComment, ForgeServiceError> {
        let (account, client) = self.resolve_client(account_id, repo)?;
        let comment = client.create_comment(repo, number, body).await?;
        self.audit.record(
            "comment.created",
            &account,
            repo,
            number,
            json!({"chars": body.len()}),
        );
        Ok(comment)
    }

    // The account that chose the default branch must also publish it.
    // A different account on the same forge cannot inherit this request.
    fn open_account(
        &self,
        repo: &ForgeRepoRef,
        original: Option<ForgeAccount>,
    ) -> Result<ForgeAccount, ForgeServiceError> {
        let Some(account) = original else {
            return self.account_for(None, repo);
        };
        self.account_for(Some(&account.account_id), repo)?;
        drop(self.current_account(&account)?);
        Ok(account)
    }

    /// Pushes a thread's branch and opens a PR.
    ///
    /// A forge that opens a PR and makes it a draft in two steps (GitCafe) can
    /// finish only the first. That is still `Ok`, since the PR exists: a
    /// caller that asked for a draft checks `summary.draft` on the answer.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_pr(
        &self,
        manager: &Arc<ThreadManager>,
        thread_id: &ThreadId,
        repo: Option<ForgeRepoRef>,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
        expect: Option<&rein_protocol::GitTarget>,
        fork_prs: bool,
        long_push: bool,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        self.open_pr_checked(
            manager,
            thread_id,
            repo,
            title,
            body,
            base,
            draft,
            expect,
            fork_prs,
            None,
            crate::git_actions::Deadline::for_client(long_push, true),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_pr_checked(
        &self,
        manager: &Arc<ThreadManager>,
        thread_id: &ThreadId,
        repo: Option<ForgeRepoRef>,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
        expect: Option<&rein_protocol::GitTarget>,
        fork_prs: bool,
        agent: Option<(crate::git_actions::RemotePin, ForgeAccount)>,
        deadline: crate::git_actions::Deadline,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        let meta = crate::git_actions::thread_info(manager, thread_id).await?;
        let workspace = PathBuf::from(meta.workspace_path);
        if let Some(expect) = expect {
            return self
                .open_pinned_pr(
                    &workspace, thread_id, repo, title, body, base, draft, expect, fork_prs, agent,
                    deadline,
                )
                .await;
        }
        let ForgeRemote { repo, remote, .. } = remote_to_open_on(
            self.detect_repo_async(&workspace.to_string_lossy()).await?,
            repo.as_ref(),
        )?;

        let generation = self.account_for(None, &repo)?;
        let account = generation.account_id.clone();
        let client = self.client(&generation)?;
        let pr = self
            .open_pr_until(
                &workspace,
                repo.clone(),
                &remote,
                None,
                None,
                title,
                body,
                base,
                draft,
                client.as_ref(),
                Some(&generation),
                deadline,
            )
            .await?;
        let _current = self.current_account(&generation)?;
        self.watch(&account, &repo, pr.summary.number);
        self.audit.record(
            "pr.opened",
            &account,
            &repo,
            pr.summary.number,
            json!({
                "base": base,
                "thread": thread_id.as_ref(),
                // What the forge opened, which can differ from the request.
                "draft": pr.summary.draft,
                "draft_requested": draft,
            }),
        );
        Ok(pr)
    }

    /// Opens a pull request for a pinned chain: after the same push the chain
    /// made, on the repository the chain decided from (see [`pinned_open`]),
    /// and only while the workspace still matches the pin.
    #[allow(clippy::too_many_arguments)]
    async fn open_pinned_pr(
        &self,
        workspace: &Path,
        thread_id: &ThreadId,
        repo: Option<ForgeRepoRef>,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
        expect: &rein_protocol::GitTarget,
        fork_prs: bool,
        agent: Option<(crate::git_actions::RemotePin, ForgeAccount)>,
        deadline: crate::git_actions::Deadline,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        let mut expect = expect.clone();
        if expect.head_commit.is_none() {
            expect.head_commit = Some(
                crate::git_actions::head_commit(workspace)
                    .await
                    .ok_or_else(|| {
                        ForgeError::Conflict("The branch has no readable commit to push.".into())
                    })?,
            );
        }
        let expect = &expect;
        let (destination, original) = agent.unzip();
        let (pinned, destination) = {
            let workspace = workspace.to_path_buf();
            let expect = expect.clone();
            let hosts = self.hosts();
            tokio::task::spawn_blocking(move || -> Result<_, ForgeServiceError> {
                let pinned = pinned_workspace(&workspace, &expect, &hosts, fork_prs)?;
                let destination = match destination {
                    Some(previous) => {
                        previous.verify(&workspace, &pinned.push_remote)?;
                        previous
                    }
                    None => crate::git_actions::RemotePin::read(&workspace, &pinned.push_remote)?,
                };
                Ok((pinned, destination))
            })
            .await
            .map_err(|error| ForgeServiceError::Local(format!("git check failed: {error}")))??
        };
        // A request on the parent needs the forge to say, again, that it is
        // the parent; the session cache makes that free after the first ask.
        // With the Labs switch off the forge is never asked: the decision
        // below refuses any other repository.
        let generation = self.open_account(&pinned.push_repo, original)?;
        let info = if fork_prs && pinned.wants_parent(expect) {
            Some(
                self.repo_info(Some(&generation.account_id), &pinned.push_repo)
                    .await?,
            )
        } else {
            None
        };
        let plan = decide_open(&pinned, repo.as_ref(), expect, info.as_ref(), fork_prs)?;
        let account = generation.account_id.clone();
        self.account_for(Some(&account), &plan.repo)?;
        let client = self.client(&generation)?;
        let pr = self
            .open_pr_until(
                workspace,
                plan.repo.clone(),
                &plan.push_remote,
                plan.head_repo.as_ref(),
                Some((expect, destination)),
                title,
                body,
                base,
                draft,
                client.as_ref(),
                Some(&generation),
                deadline,
            )
            .await?;
        let _current = self.current_account(&generation)?;
        self.watch(&account, &plan.repo, pr.summary.number);
        self.audit.record(
            "pr.opened",
            &account,
            &plan.repo,
            pr.summary.number,
            json!({
                "base": base,
                "thread": thread_id.as_ref(),
                "draft": pr.summary.draft,
                "draft_requested": draft,
                "from_fork": plan.head_repo.is_some(),
            }),
        );
        Ok(pr)
    }

    /// The forge host table, for naming a remote's repository: the public and
    /// configured hosts, and the servers the connected accounts are on.
    pub fn hosts(&self) -> ForgeHosts {
        let accounts = self
            .accounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ssh_hosts.extend(&self.configured_hosts, &accounts)
    }

    /// Pushes when the remote needs it, then opens the PR with `client`.
    ///
    /// Split from [`Self::open_pr`] so a test can hand in a client pointed at
    /// a local forge server while the push still runs against a real remote.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    async fn open_pr_in(
        &self,
        workspace: &Path,
        repo: ForgeRepoRef,
        remote: &str,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
        client: &dyn Forge,
        generation: Option<&ForgeAccount>,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        self.open_pr_until(
            workspace,
            repo,
            remote,
            None,
            None,
            title,
            body,
            base,
            draft,
            client,
            generation,
            crate::git_actions::Deadline::after(crate::git_actions::OPEN_PR_BUDGET),
        )
        .await
    }

    /// [`Self::open_pr_in`] inside the deadline the whole open shares.
    ///
    /// The forge request gets what is left of that deadline, so a rate-limit
    /// wait is either covered by it or refused before it, never slept through.
    /// `head_repo` is the fork the branch was pushed to when the request
    /// opens on the main project (`repo`).
    #[allow(clippy::too_many_arguments)]
    async fn open_pr_until(
        &self,
        workspace: &Path,
        repo: ForgeRepoRef,
        remote: &str,
        head_repo: Option<&ForgeRepoRef>,
        expect: Option<(&rein_protocol::GitTarget, crate::git_actions::RemotePin)>,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
        client: &dyn Forge,
        generation: Option<&ForgeAccount>,
        deadline: crate::git_actions::Deadline,
    ) -> Result<ForgePullRequest, ForgeServiceError> {
        let branch = match &expect {
            Some((pin, _)) => pin.branch.clone(),
            None => {
                let path = workspace.to_owned();
                tokio::task::spawn_blocking(move || crate::fs::git::branch(&path))
                    .await
                    .map_err(|error| ForgeError::Local(error.to_string()))?
                    .ok_or_else(|| {
                        ForgeError::Local(
                            "the workspace has a detached HEAD; check out a branch".into(),
                        )
                    })?
            }
        };
        // One budget for the lookup, the push and the forge request, so the
        // whole open never outlives the dialog's wait (see OPEN_PR_BUDGET).
        let permission = generation.map_or_else(crate::server::current_permission, |account| {
            let _ = OPEN_ACCOUNT.try_with(|selected| {
                let _ = selected.set(account.clone());
            });
            Some(self.open_permission(account))
        });
        crate::server::checked_task(permission, async {
            if let Some(account) = generation {
                drop(self.current_account(account)?);
            }
            let (pushed, _writer) =
                crate::git_actions::push_pr(workspace, remote, &branch, deadline, expect).await?;
            if let Some(account) = generation {
                drop(self.current_account(account)?);
            }
            // A retry after a timeout the forge had already committed, or a
            // second click, reuses the open PR for this head and base, and only
            // when its head is the commit just pushed (a fork's branch of the
            // same name is someone else's).
            rein_forge::open_pr_idempotent(
                client,
                &repo,
                &ForgeNewPr {
                    title: title.to_owned(),
                    body: body.to_owned(),
                    head: branch,
                    base: base.to_owned(),
                    draft,
                    head_repo: head_repo.cloned(),
                },
                Some(&pushed),
                deadline.step(crate::git_actions::PR_FORGE_RESERVE),
            )
            .await
            .map_err(Into::into)
        })
        .await
    }

    /// Renders a PR's context and hands it to an existing or new agent thread.
    /// With `review_thread_id` the context is that one conversation.
    #[allow(clippy::too_many_arguments)]
    pub async fn hand_pr_to_agent(
        &self,
        manager: &Arc<ThreadManager>,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
        thread_id: Option<&ThreadId>,
        target: Option<ForgeAgentTarget>,
        review_thread_id: Option<&str>,
    ) -> Result<ForgeHandoff, ForgeServiceError> {
        let generation = self.account_for(account_id, repo)?;
        // One read set, retried as a whole once if a CLI token was refreshed.
        let (account, (pr, context, checks)) = self
            .with_client(account_id, repo, |client| async move {
                let pr = client.get_pr(repo, number).await?;
                let threads = client.list_comments(repo, number).await?.threads;
                let Some(id) = review_thread_id else {
                    let checks = client.list_checks(repo, number).await?;
                    let context = pr_context_for_agent(&pr, &threads, &checks);
                    return Ok((pr, context, Some(checks)));
                };
                let thread = threads
                    .iter()
                    .find(|thread| thread.thread_id == id)
                    .ok_or_else(|| {
                        ForgeError::NotFound(format!(
                            "that review thread is no longer on {}#{number}",
                            repo.full_name()
                        ))
                    })?;
                let context = review_thread_for_agent(&pr, thread);
                Ok((pr, context, None))
            })
            .await?;
        {
            let _current = self.current_account(&generation)?;
            self.watch(&account, repo, number);
            if let Some(checks) = &checks {
                self.remember_checks(&account, repo, number, checks);
            }
            self.note_pr_state(&account, repo, number, pr.summary.state);
        }
        crate::server::check_effect().map_err(|error| ForgeError::Conflict(error.message))?;
        let (thread_id, turn_id) = match thread_id {
            Some(thread_id) => {
                let accepted = manager
                    .send_message(thread_id, context.clone(), Vec::new())
                    .await?;
                (accepted.thread_id, Some(accepted.turn_id))
            }
            None => {
                let target = target.ok_or_else(|| {
                    ForgeError::InvalidRequest(
                        "a target is required when no thread is linked".into(),
                    )
                })?;
                let created = manager
                    .create_thread(NewThread {
                        thread_id: None,
                        parent_thread_id: None,
                        subagent_id: None,
                        host: target.host,
                        harness: target.harness,
                        agent_id: None,
                        workspace_path: target.workspace_path,
                        model: target.model,
                        prompt: context.clone(),
                        attachments: Vec::new(),
                        runtime_mode: RuntimeMode::ApprovalRequired,
                        reasoning_effort: None,
                        fast: false,
                        worktree: None,
                        start_from_origin: false,
                        chat: false,
                        start_id: None,
                    })
                    .await?;
                (created.thread_id, Some(created.turn_id))
            }
        };

        self.audit.record(
            "pr.handed_to_agent",
            &account,
            repo,
            number,
            json!({"thread": thread_id.as_ref()}),
        );
        Ok(ForgeHandoff {
            thread_id,
            turn_id,
            context,
            pr: pr.summary,
        })
    }

    fn insert_account(&self, account: ForgeAccount) -> Result<(), ForgeServiceError> {
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        accounts.push(account);
        if let Err(error) = save_accounts(&self.accounts_path, &accounts) {
            accounts.pop();
            return Err(error);
        }
        Ok(())
    }

    /// Resolves the account and client for a repository.
    fn resolve_client(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<(String, Arc<dyn Forge>), ForgeServiceError> {
        let account = self.account_for(account_id, repo)?;
        let client = self.client(&account)?;
        Ok((account.account_id, client))
    }

    // An agent may have no connection, and older clients can ask Git
    // to choose the repo. Carry the resolved account through the blocking
    // push and the forge's own rate-limit waits in both cases.
    pub(crate) fn open_permission(&self, account: &ForgeAccount) -> crate::server::Permission {
        let caller = crate::server::current_permission();
        let generation = account.clone();
        let accounts = Arc::clone(&self.accounts);
        crate::server::Permission::new(move || {
            if let Some(caller) = &caller {
                caller.check()?;
            }
            Self::require_account(&accounts, &generation)
                .map(drop)
                .map_err(ForgeServiceError::into_proto)
        })
    }

    // The daemon creates a new account id and creation time on each add.
    // Hold this guard only across synchronous publication, never over network I/O.
    pub(crate) fn current_account(
        &self,
        generation: &ForgeAccount,
    ) -> Result<std::sync::RwLockReadGuard<'_, Vec<ForgeAccount>>, ForgeServiceError> {
        Self::require_account(&self.accounts, generation)
    }

    fn require_account<'a>(
        accounts: &'a RwLock<Vec<ForgeAccount>>,
        generation: &ForgeAccount,
    ) -> Result<std::sync::RwLockReadGuard<'a, Vec<ForgeAccount>>, ForgeServiceError> {
        let accounts = accounts.read().unwrap_or_else(|e| e.into_inner());
        if !accounts
            .iter()
            .any(|a| a.account_id == generation.account_id && a.created_at == generation.created_at)
        {
            return Err(ForgeError::NotConfigured(
                "The forge account was removed. Choose an account and try again.".into(),
            )
            .into());
        }
        Ok(accounts)
    }

    pub(crate) fn account_for(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeAccount, ForgeServiceError> {
        let account = match account_id {
            Some(account_id) => {
                let accounts = self
                    .accounts
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                accounts
                    .iter()
                    .find(|account| account.account_id == account_id)
                    .cloned()
                    .ok_or_else(|| {
                        ForgeError::NotConfigured(format!("no forge account {account_id}"))
                    })?
            }
            None => {
                let accounts = self
                    .accounts
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut matches = accounts
                    .iter()
                    .filter(|account| account_matches_repo(account, repo));
                let first = matches.next().cloned().ok_or_else(|| {
                    ForgeError::NotConfigured(format!(
                        "no {} account for {}",
                        repo.forge.display_name(),
                        repo.base_url
                    ))
                })?;
                if matches.next().is_some() {
                    return Err(ForgeError::InvalidRequest(format!(
                        "several {} accounts match {}; name account_id",
                        repo.forge.display_name(),
                        repo.base_url
                    ))
                    .into());
                }
                first
            }
        };
        if !account_matches_repo(&account, repo) {
            return Err(ForgeError::InvalidRequest(format!(
                "account {} is for {} at {}, not {} at {}",
                account.account_id,
                account.forge.display_name(),
                account.base_url,
                repo.forge.display_name(),
                repo.base_url
            ))
            .into());
        }
        Ok(account)
    }

    /// Returns the cached client, building it from the stored token if needed.
    fn client(&self, account: &ForgeAccount) -> Result<Arc<dyn Forge>, ForgeServiceError> {
        let _current = self.current_account(account)?;
        if let Some(client) = self
            .clients
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&account.account_id)
            .cloned()
        {
            return Ok(client);
        }
        self.check_offered(account.forge)?;
        let token = if account.source.stores_token() {
            self.tokens
                .load(&account.account_id)?
                .ok_or_else(|| ForgeError::Unauthorized {
                    forge: account.forge,
                    message: "the stored token is missing; add the account again".into(),
                })?
        } else {
            String::new()
        };
        let client = client_for_with_budget(account, &token, self.requests_per_minute)?;
        self.clients
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(account.account_id.clone(), Arc::clone(&client));
        Ok(client)
    }

    /// Starts polling a PR's checks, or keeps polling it: every client read
    /// counts as interest and restarts the watch's time to live.
    fn watch(&self, account_id: &str, repo: &ForgeRepoRef, number: u32) {
        let now = Instant::now();
        self.watches
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((account_id.to_owned(), repo.clone(), number))
            .or_insert_with(|| WatchState::new(now))
            .read_at = now;
    }

    /// Registers connection `id` as listening for pushed checks updates until
    /// the returned guard is dropped.
    pub fn listen(self: &Arc<Self>, id: u64) -> ForgeListener {
        self.listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .live
            .insert(id);
        ForgeListener {
            service: Arc::downgrade(self),
            id,
        }
    }

    pub(crate) fn has_reader(
        &self,
        id: u64,
        account: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> bool {
        self.watches
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(account.to_owned(), repo.clone(), number))
            .is_some_and(|state| state.readers.contains(&id))
    }

    pub(crate) fn forget_reads(&self, id: u64) {
        let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        listeners.recent.remove(&id);
        for watch in self
            .watches
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .values_mut()
        {
            watch.readers.remove(&id);
        }
    }

    /// Notes that listening connection `id` just read a PR: its watch lives
    /// while the connection does, polled slowly once its time to live passed.
    /// Only the connection's [`READS_PER_LISTENER`] most recent PRs count.
    pub fn note_reader(&self, id: u64, repo: &ForgeRepoRef, number: u32) {
        if let Ok(account) = self.account_for(None, repo) {
            self.note_reader_if(id, &account.account_id, repo, number, || true);
        }
    }

    pub(crate) fn note_reader_if(
        &self,
        id: u64,
        account: &str,
        repo: &ForgeRepoRef,
        number: u32,
        current: impl Fn() -> bool,
    ) {
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !current() || !listeners.live.contains(&id) {
            return;
        }
        let recent = listeners.recent.entry(id).or_default();
        let key = (account.to_owned(), repo.clone(), number);
        recent.retain(|seen| *seen != key);
        recent.push_front(key.clone());
        let mut watches = self.watches.write().unwrap_or_else(|e| e.into_inner());
        if recent.len() > READS_PER_LISTENER
            && let Some(old) = recent.pop_back()
            && let Some(watch) = watches.get_mut(&old)
        {
            watch.readers.remove(&id);
        }
        if let Some(watch) = watches.get_mut(&key) {
            watch.readers.insert(id);
        }
    }

    /// Stops or resumes polling a watched PR by what its last read said.
    fn note_pr_state(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
        state: rein_protocol::ForgePrState,
    ) {
        let ended = matches!(
            state,
            rein_protocol::ForgePrState::Merged | rein_protocol::ForgePrState::Closed
        );
        if let Some(watch) = self
            .watches
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&(account_id.to_owned(), repo.clone(), number))
        {
            watch.ended = ended;
            if ended {
                watch.pending_head = None;
            }
        }
    }

    /// The PRs whose checks the 30-second poller reads, for daemon tests.
    #[cfg(test)]
    pub(crate) fn watched_prs(&self) -> Vec<(String, ForgeRepoRef, u32)> {
        self.watches
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Registers a PR's checks as read by a client, with what they said.
    fn remember_checks(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
        checks: &ForgeChecks,
    ) {
        let now = Instant::now();
        let mut watches = self
            .watches
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let watch = watches
            .entry((account_id.to_owned(), repo.clone(), number))
            .or_insert_with(|| WatchState::new(now));
        watch.read_at = now;
        watch.signature = Some(checks_signature(checks));
        watch.observed(checks, now);
    }

    /// Only a checks read can renew this evidence, never opening a comments page.
    pub(crate) fn recent_pending(
        &self,
        account: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Option<String> {
        let watches = self.watches.read().unwrap_or_else(|e| e.into_inner());
        let watch = watches.get(&(account.to_owned(), repo.clone(), number))?;
        let (head, at) = watch.pending_head.as_ref()?;
        (!watch.ended && at.elapsed() < Duration::from_secs(120)).then(|| head.clone())
    }

    fn start_poller(self: &Arc<Self>) {
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move { service.poll_loop().await });
        if let Ok(mut poller) = self.poller.lock() {
            *poller = Some(handle);
        }
    }

    async fn poll_loop(self: Arc<Self>) {
        let base = std::env::var("REIN_FORGE_POLL_SECS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value >= 5)
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(DEFAULT_POLL_SECS));
        loop {
            let live = self
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .live
                .clone();
            let due = take_due(
                &mut self
                    .watches
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                Instant::now(),
                &live,
            );
            for (account_id, repo, number) in due {
                // Nobody is waiting on this read: it is a background poll and
                // leaves the rate-limit reserve to the person's own clicks.
                let repo_ref = &repo;
                let Ok(generation) = self.account_for(Some(&account_id), &repo) else {
                    continue;
                };
                let result = rein_forge::background(self.with_client(
                    Some(account_id.as_str()),
                    repo_ref,
                    move |client| async move { client.list_checks(repo_ref, number).await },
                ))
                .await
                .map(|(_account, checks)| checks)
                .map_err(|error| error.to_string());
                let Ok(_current) = self.current_account(&generation) else {
                    continue;
                };
                let key = (account_id, repo.clone(), number);
                let mut watches = self
                    .watches
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // Removed while it was read (an account removal, an expiry).
                let Some(state) = watches.get_mut(&key) else {
                    continue;
                };
                match result {
                    Ok(checks) => {
                        let changed = state.polled(Instant::now(), base, &checks);
                        drop(watches);
                        if changed {
                            let _ = self.updates.send(ForgeChecksUpdate {
                                generation: generation.clone(),
                                repo: repo.clone(),
                                number,
                                checks,
                            });
                        }
                    }
                    Err(error) => {
                        state.failed(Instant::now(), base);
                        tracing::debug!(%error, pr = number, "forge checks poll failed");
                    }
                }
            }
            tokio::time::sleep(base).await;
        }
    }
}

/// The session cache key of one repository: forge, host, and the owner and
/// name without case, as the forges compare them.
pub(crate) fn repo_info_key(repo: &ForgeRepoRef) -> String {
    format!(
        "{:?}|{}|{}/{}",
        repo.forge,
        repo.base_url.trim_end_matches('/').to_ascii_lowercase(),
        repo.owner.to_ascii_lowercase(),
        repo.repo.to_ascii_lowercase()
    )
}

/// The workspace side of a pinned open, read offline: where the branch is
/// pushed, and the remotes that may hold its main project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinnedWorkspace {
    /// The remote the branch is pushed to before the open.
    pub push_remote: String,
    /// The repository that remote's push URL names.
    pub push_repo: ForgeRepoRef,
    /// Remotes whose fetch URL names another repository on the same forge.
    pub candidates: Vec<rein_protocol::GitPrCandidate>,
}

impl PinnedWorkspace {
    /// Whether the pin asks for a request on another repository than the push
    /// repository, which only the forge can confirm.
    pub fn wants_parent(&self, expect: &rein_protocol::GitTarget) -> bool {
        expect
            .base_repo
            .as_ref()
            .is_some_and(|base| !crate::git_actions::same_repo(base, &self.push_repo))
    }
}

/// Where a pinned chain's pull request opens and from which branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinnedOpen {
    /// The remote the branch is pushed to before the open.
    pub push_remote: String,
    /// The repository the request opens on: the confirmed parent for a fork,
    /// else the push repository.
    pub repo: ForgeRepoRef,
    /// The fork the branch lives in, when it is not `repo`.
    pub head_repo: Option<ForgeRepoRef>,
}

/// Reads the workspace for a pinned open, refusing it when the branch, push
/// remote or push URL moved (the same check as every pinned write).
pub(crate) fn pinned_workspace(
    workspace: &Path,
    expect: &rein_protocol::GitTarget,
    hosts: &ForgeHosts,
    fork_prs: bool,
) -> Result<PinnedWorkspace, ForgeServiceError> {
    let push_remote = expect.push_remote.clone().ok_or_else(|| {
        ForgeError::InvalidRequest("a pull request needs the remote its branch is pushed to".into())
    })?;
    crate::git_actions::check_target(workspace, expect, "pushed or opened")?;
    let mut target = crate::git_actions::push_target_blocking(workspace, &expect.branch)
        .ok_or_else(|| {
            crate::git_actions::GitActionError::Conflict(format!(
                "{} has no remote to push to, so nothing was pushed or opened",
                expect.branch
            ))
        })?;
    crate::git_actions::resolve_push_repo(workspace, &mut target, hosts, fork_prs);
    let push_repo = target.repo.clone().ok_or_else(|| {
        ForgeError::Conflict(format!(
            "{push_remote} pushes to {}, which is not a supported forge repository; nothing was pushed or opened",
            target.url
        ))
    })?;
    Ok(PinnedWorkspace {
        push_remote,
        push_repo,
        candidates: target.pr_candidates,
    })
}

/// Decides where a pinned open goes.
///
/// A pin that names no repository, or the push repository, opens on the push
/// repository, exactly as before forks were routed. A pin that names another
/// repository opens there only while the forge still says it is the push
/// repository's parent (`info`) and a remote still fetches it; anything else
/// is refused, so a changed upstream or a fork relationship the forge does not
/// confirm never sends the request somewhere else. The repository the client
/// asked for must be the one chosen.
pub(crate) fn decide_open(
    pinned: &PinnedWorkspace,
    asked: Option<&ForgeRepoRef>,
    expect: &rein_protocol::GitTarget,
    info: Option<&rein_protocol::ForgeRepoInfo>,
    fork_prs: bool,
) -> Result<PinnedOpen, ForgeServiceError> {
    use crate::git_actions::same_repo;
    let push_repo = &pinned.push_repo;
    let repo = match expect.base_repo.as_ref() {
        Some(base) if !same_repo(base, push_repo) && !fork_prs => {
            return Err(ForgeError::Conflict(format!(
                "a pull request from {} opens on {}, where it is pushed; opening it on {} needs Settings → Labs → Open fork pull requests in the main project, so nothing was pushed or opened",
                expect.branch,
                push_repo.full_name(),
                base.full_name(),
            ))
            .into());
        }
        Some(base) if !same_repo(base, push_repo) => {
            let parent = info.and_then(|info| info.parent.as_ref());
            if !parent.is_some_and(|parent| same_repo(&parent.repo, base)) {
                return Err(ForgeError::Conflict(format!(
                    "{} is not a fork of {} on the forge ({}), so nothing was pushed or opened; run the action again",
                    push_repo.full_name(),
                    base.full_name(),
                    parent.map_or_else(
                        || "the forge names no parent".to_owned(),
                        |parent| format!("its parent is {}", parent.repo.full_name())
                    ),
                ))
                .into());
            }
            if !pinned
                .candidates
                .iter()
                .any(|candidate| same_repo(&candidate.repo, base))
            {
                return Err(ForgeError::Conflict(format!(
                    "a pull request from {} would now open on {}, not {}: no remote of this workspace fetches {} any more, so nothing was pushed or opened; run the action again",
                    expect.branch,
                    push_repo.full_name(),
                    base.full_name(),
                    base.full_name(),
                ))
                .into());
            }
            base.clone()
        }
        _ => push_repo.clone(),
    };
    if let Some(asked) = asked
        && !same_repo(asked, &repo)
    {
        let message = if same_repo(&repo, push_repo) {
            format!(
                "{} is not where {} pushes ({} pushes to {}); nothing was pushed or opened",
                asked.full_name(),
                expect.branch,
                pinned.push_remote,
                push_repo.full_name(),
            )
        } else {
            format!(
                "{} is not where a pull request from {} opens ({} pushes to the fork {}, and the request opens on {}); nothing was pushed or opened",
                asked.full_name(),
                expect.branch,
                pinned.push_remote,
                push_repo.full_name(),
                repo.full_name(),
            )
        };
        return Err(ForgeError::Conflict(message).into());
    }
    let head_repo = (!same_repo(&repo, push_repo)).then(|| push_repo.clone());
    Ok(PinnedOpen {
        push_remote: pinned.push_remote.clone(),
        repo,
        head_repo,
    })
}

/// The workspace remote a pull request on `repo` is pushed to and opened on,
/// or the first forge remote when the caller names no repository.
///
/// A repository the workspace has no remote for is refused: the branch would
/// otherwise be pushed to a project it does not belong to.
fn remote_to_open_on(
    remotes: Vec<ForgeRemote>,
    repo: Option<&ForgeRepoRef>,
) -> Result<ForgeRemote, ForgeError> {
    let checkout = remotes.first().map(|remote| remote.repo.full_name());
    let found = match repo {
        Some(repo) => remotes
            .into_iter()
            .find(|remote| crate::git_actions::same_repo(&remote.repo, repo)),
        None => remotes.into_iter().next(),
    };
    found.ok_or_else(|| match (repo, checkout) {
        (Some(repo), Some(checkout)) => ForgeError::InvalidRequest(format!(
            "this thread works in {checkout}, not in {}; choose a thread of that repository",
            repo.full_name()
        )),
        _ => ForgeError::NotConfigured("no supported forge remote in this workspace".into()),
    })
}

fn load_accounts(path: &Path) -> Result<Vec<ForgeAccount>, ForgeServiceError> {
    crate::atomic_file::read_json(path)
        .map(Option::unwrap_or_default)
        .map_err(|error| {
            ForgeServiceError::Local(format!("read forge accounts {}: {error}", path.display()))
        })
}

fn save_accounts(path: &Path, accounts: &[ForgeAccount]) -> Result<(), ForgeServiceError> {
    let bytes = serde_json::to_vec_pretty(accounts)?;
    crate::atomic_file::write_atomic(path, &bytes)?;
    Ok(())
}

/// Chooses the Bitbucket credential scheme from what the user supplied.
///
/// A username (the Atlassian account email) means an API token (HTTP Basic).
/// Without one the token is a workspace, project or repository access token
/// (Bearer). The chosen source is stored so later client construction makes
/// the same decision.
fn bitbucket_auth_source(
    forge: ForgeKind,
    source: ForgeCredentialSource,
    username: Option<String>,
) -> (ForgeCredentialSource, Option<String>) {
    match (forge, source, username) {
        (ForgeKind::Bitbucket, ForgeCredentialSource::Pat, Some(username)) => {
            (ForgeCredentialSource::BitbucketApiToken, Some(username))
        }
        (ForgeKind::Bitbucket, ForgeCredentialSource::Pat, None) => {
            (ForgeCredentialSource::BitbucketAccessToken, None)
        }
        (_, source, username) => (source, username),
    }
}

/// Whether a stored account serves a repository.
///
/// Azure DevOps also matches the legacy `DefaultCollection` form, so a remote
/// that spells `https://<org>.visualstudio.com/DefaultCollection` resolves the
/// account added as `https://<org>.visualstudio.com` (and the other way
/// round).
fn account_matches_repo(account: &ForgeAccount, repo: &ForgeRepoRef) -> bool {
    account.forge == repo.forge
        && rein_forge::base_urls_match(account.forge, &account.base_url, &repo.base_url)
}

fn checks_signature(checks: &ForgeChecks) -> String {
    let mut signature = format!(
        "{:?}:{}:{}:{}:{}",
        checks.state, checks.total, checks.passed, checks.failed, checks.pending
    );
    for check in &checks.checks {
        signature.push('|');
        signature.push_str(&check.name);
        signature.push(':');
        signature.push_str(&format!("{:?}:{:?}", check.status, check.expected));
    }
    signature
}

/// Refuses an issue edit over something newer: `changed` names the field.
pub(crate) fn refuse_newer(changed: Option<&'static str>) -> Result<(), ForgeServiceError> {
    match changed {
        None => Ok(()),
        Some(what) => Err(rein_forge::ForgeError::Conflict(format!(
            "{what} was changed on the tracker after you started editing, so nothing was saved"
        ))
        .into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn remote_discovery_ends_a_git_that_never_answers() {
        use crate::worktrees::git;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("git");
        std::fs::write(&program, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        git::OBSERVATION_LIMIT.with(|limit| limit.set(Some(Duration::from_millis(100))));
        let started = Instant::now();
        let result = git::network_unix_tests::with_git(program, || {
            detect_repos(dir.path(), &ForgeHosts::empty())
        });
        git::OBSERVATION_LIMIT.with(|limit| limit.set(None));
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn account_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ACCOUNTS_FILE);
        let account = ForgeAccount {
            account_id: "acct_1".into(),
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            username: Some("alice".into()),
            display_name: Some("Alice".into()),
            scopes: vec!["repo".into()],
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        save_accounts(&path, std::slice::from_ref(&account)).unwrap();
        assert_eq!(load_accounts(&path).unwrap(), vec![account]);
    }

    /// A power cut or a typo must not lock the person out of the computer.
    #[tokio::test]
    async fn a_damaged_file_never_stops_the_service() {
        for damaged in crate::atomic_file::DAMAGED {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(ACCOUNTS_FILE);
            let hosts = dir.path().join(HOSTS_FILE);
            std::fs::write(&path, damaged).unwrap();
            std::fs::write(&hosts, damaged).unwrap();
            let service = ForgeService::open(dir.path()).unwrap();
            assert!(service.list_accounts().0.is_empty());
            assert!(service.hosts().get("github.com").is_some());
            assert_eq!(
                crate::atomic_file::set_aside_in(dir.path()),
                [damaged.to_vec()]
            );
            // A person writes the hosts file by hand: it stays where it is.
            assert_eq!(std::fs::read(&hosts).unwrap(), damaged);
            save_accounts(&path, &[]).unwrap();
            assert!(load_accounts(&path).unwrap().is_empty());
            service.shutdown();
        }
    }

    #[tokio::test]
    async fn the_capability_list_names_only_forges() {
        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open_with(dir.path(), false).unwrap();
        let (_, entries) = service.list_accounts();
        assert_eq!(entries.len(), 9);
        for forge in [
            ForgeKind::GitHub,
            ForgeKind::GitLab,
            ForgeKind::Gitea,
            ForgeKind::Forgejo,
            ForgeKind::Bitbucket,
            ForgeKind::BitbucketDataCenter,
            ForgeKind::AzureDevOps,
            ForgeKind::GitCafe,
            ForgeKind::CursorOrigin,
        ] {
            assert!(
                entries.iter().any(|entry| entry.forge == forge),
                "{forge:?} has a capability row"
            );
        }
        // Linear's row is not part of this list: the response carries it in
        // its own `linear` field so older clients keep their old shape.
        assert!(crate::linear::capabilities().issues.read);
        service.shutdown();
    }

    /// Off, the beta is not offered, not recognised and not reachable.
    #[tokio::test]
    async fn tanstack_source_stays_out_of_sight_until_it_is_turned_on() {
        assert!(is_on(Some("1")) && is_on(Some(" TRUE ")));
        assert!(!is_on(None) && !is_on(Some("")) && !is_on(Some("0")));

        let dir = tempfile::tempdir().unwrap();
        let offers = |service: &ForgeService| {
            service
                .list_accounts()
                .1
                .iter()
                .any(|entry| entry.forge == ForgeKind::TanStackSource)
        };
        let off = ForgeService::open_with(dir.path(), false).unwrap();
        off.shutdown();
        assert!(!offers(&off));
        assert!(off.hosts().get("source.tanstack.com").is_none());
        let source = "https://source.tanstack.com";
        let added = off
            .add_account(
                ForgeKind::TanStackSource,
                source,
                "token",
                None,
                ForgeCredentialSource::Pat,
                None,
            )
            .await;
        let imported = off
            .import_cli_account(ForgeKind::TanStackSource, None)
            .await;
        for refused in [added, imported] {
            let error = refused.expect_err("the beta is off").to_string();
            assert!(error.contains(TANSTACK_SOURCE_ENV), "{error}");
        }

        // An account from when it was on stays listed, and sends nothing.
        let account = ForgeAccount {
            account_id: "acct_source".into(),
            forge: ForgeKind::TanStackSource,
            base_url: source.into(),
            username: Some("ada".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        off.insert_account(account.clone()).unwrap();
        assert_eq!(off.list_accounts().0, vec![account.clone()]);
        assert!(off.client(&account).is_err());

        let on = ForgeService::open_with(dir.path(), true).unwrap();
        on.shutdown();
        assert!(offers(&on));
        assert!(on.hosts().get("source.tanstack.com").is_some());
    }

    /// Origin's logins cannot be copied, so a pasted token is refused before
    /// anything is sent or stored.
    #[tokio::test]
    async fn cursor_origin_takes_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open_with(dir.path(), false).unwrap();
        service.shutdown();
        let error = service
            .add_account(
                ForgeKind::CursorOrigin,
                rein_forge::CURSOR_ORIGIN_BASE_URL,
                "token",
                None,
                ForgeCredentialSource::Pat,
                None,
            )
            .await
            .expect_err("no token");
        assert!(error.to_string().contains("origin auth login"), "{error}");
        assert!(service.list_accounts().0.is_empty());

        // A connected account needs no stored secret to act.
        let account = ForgeAccount {
            account_id: "acct_origin".into(),
            forge: ForgeKind::CursorOrigin,
            base_url: rein_forge::CURSOR_ORIGIN_BASE_URL.into(),
            username: Some("ada@acme.dev".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::OriginCli,
            created_at: Utc::now(),
        };
        service.insert_account(account.clone()).unwrap();
        assert!(service.client(&account).is_ok());
        let again = service
            .import_cli_account(ForgeKind::CursorOrigin, None)
            .await
            .expect_err("one login per computer");
        assert!(again.to_string().contains("ada@acme.dev"), "{again}");
    }

    /// The server's own answer makes its SSH remotes known, and removing the
    /// account forgets them.
    #[tokio::test]
    async fn a_data_center_account_teaches_its_hosts() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bitbucket/rest/api/latest/application-properties"))
            .and(header("authorization", "Bearer dc-token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-ausername", "ada%40acme")
                    .set_body_json(json!({"version": "9.4.0"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bitbucket/rest/api/latest/repos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{"slug": "shop", "links": {"clone": [
                    {"name": "http", "href": "https://acme.test/bitbucket/scm/web/shop.git"},
                    {"name": "ssh", "href": "ssh://git@ssh.acme.test:7999/web/shop.git"}
                ]}}],
                "isLastPage": true
            })))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open_with(dir.path(), false).unwrap();
        service.shutdown();
        let base_url = format!("{}/bitbucket", server.uri());
        let account = service
            .add_account(
                ForgeKind::BitbucketDataCenter,
                &format!("{base_url}/"),
                "dc-token",
                None,
                ForgeCredentialSource::Pat,
                None,
            )
            .await
            .unwrap();
        assert_eq!(account.username.as_deref(), Some("ada@acme"));
        assert_eq!(account.base_url, base_url);
        let known = service.hosts().get("ssh.acme.test").cloned().unwrap();
        assert_eq!(known.kind, ForgeKind::BitbucketDataCenter);
        assert_eq!(known.base_url, base_url);

        // Leave no stored credential behind in the developer's keychain.
        service.remove_account(&account.account_id).unwrap();
        assert!(service.hosts().get("ssh.acme.test").is_none());
    }

    #[test]
    fn missing_account_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            load_accounts(&dir.path().join(ACCOUNTS_FILE))
                .unwrap()
                .is_empty()
        );
    }

    fn watch_key(number: u32) -> WatchKey {
        (
            "acct".into(),
            ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: "o".into(),
                repo: "r".into(),
            },
            number,
        )
    }

    #[test]
    fn a_watch_nobody_reads_expires_once_its_checks_finished() {
        let nobody = std::collections::HashSet::new();
        let start = Instant::now();
        let mut watches = HashMap::new();
        watches.insert(watch_key(1), WatchState::new(start));
        let mut running = WatchState::new(start);
        running.pending = true;
        watches.insert(watch_key(2), running);

        let later = start + WATCH_IDLE_TTL;
        let due = take_due(&mut watches, later, &nobody);
        assert_eq!(
            due,
            vec![watch_key(2)],
            "only the running checks are polled"
        );
        assert_eq!(watches.len(), 1, "the finished watch was dropped");

        // Checks that never finish still stop being polled eventually.
        assert!(take_due(&mut watches, start + WATCH_MAX_TTL, &nobody).is_empty());
        assert!(watches.is_empty());
    }

    #[test]
    fn a_failing_watch_backs_off_alone() {
        let nobody = std::collections::HashSet::new();
        let start = Instant::now();
        let base = Duration::from_secs(DEFAULT_POLL_SECS);
        let mut watches = HashMap::new();
        watches.insert(watch_key(1), WatchState::new(start));
        watches.insert(watch_key(2), WatchState::new(start));
        let mut due = take_due(&mut watches, start, &nobody);
        due.sort_by_key(|key| key.2);
        assert_eq!(due, vec![watch_key(1), watch_key(2)]);

        let repo = watch_key(1).1;
        let checks = rein_forge::finish_checks(&repo, 1, "sha".into(), Vec::new());
        watches
            .get_mut(&watch_key(1))
            .expect("watch")
            .polled(start, base, &checks);
        let failing = watches.get_mut(&watch_key(2)).expect("watch");
        failing.failed(start, base);
        failing.failed(start, base);

        // One interval later the healthy watch is due again; the failing one
        // waits out its own backoff (four intervals after two failures).
        assert_eq!(
            take_due(&mut watches, start + base, &nobody),
            vec![watch_key(1)]
        );
        let mut due = take_due(&mut watches, start + base * 4, &nobody);
        due.sort_by_key(|key| key.2);
        assert_eq!(due, vec![watch_key(1), watch_key(2)]);
    }

    #[test]
    fn an_ended_pull_request_is_not_polled() {
        let nobody = std::collections::HashSet::new();
        let start = Instant::now();
        let mut watches = HashMap::new();
        let mut merged = WatchState::new(start);
        merged.ended = true;
        watches.insert(watch_key(1), merged);
        assert!(take_due(&mut watches, start, &nobody).is_empty());
        assert!(take_due(&mut watches, start + WATCH_IDLE_TTL, &nobody).is_empty());
        assert!(watches.is_empty(), "and it is dropped once nobody reads it");
    }

    #[test]
    fn a_watch_someone_listens_for_outlives_its_time_to_live() {
        let start = Instant::now();
        let mut watches = HashMap::new();
        let mut listened = WatchState::new(start);
        listened.readers.insert(7);
        watches.insert(watch_key(1), listened);
        watches.insert(watch_key(2), WatchState::new(start));
        let live = std::collections::HashSet::from([7]);

        // Past every time to live: the listened PR stays, polled slowly.
        let later = start + WATCH_MAX_TTL;
        assert_eq!(take_due(&mut watches, later, &live), vec![watch_key(1)]);
        assert_eq!(watches.len(), 1, "the PR nobody listens for was dropped");
        let repo = watch_key(1).1;
        let checks = rein_forge::finish_checks(&repo, 1, "sha".into(), Vec::new());
        let base = Duration::from_secs(DEFAULT_POLL_SECS);
        watches
            .get_mut(&watch_key(1))
            .expect("watch")
            .polled(later, base, &checks);
        assert!(take_due(&mut watches, later + base, &live).is_empty());
        assert_eq!(
            take_due(&mut watches, later + LISTENED_POLL, &live),
            vec![watch_key(1)]
        );

        // Its connection closed: the watch ends.
        let nobody = std::collections::HashSet::new();
        assert!(take_due(&mut watches, later + LISTENED_POLL, &nobody).is_empty());
        assert!(watches.is_empty());
    }

    #[tokio::test]
    async fn a_connection_keeps_its_recent_reads_alive_until_it_closes() {
        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open(dir.path()).unwrap();
        service.shutdown();
        let listener = service.listen(9);
        for number in 1..=(READS_PER_LISTENER as u32 + 1) {
            let (_, repo, _) = watch_key(number);
            service.watch("acct", &repo, number);
            service.note_reader_if(9, "acct", &repo, number, || true);
        }
        let readers = |number: u32| {
            service
                .watches
                .read()
                .unwrap()
                .get(&watch_key(number))
                .map(|state| state.readers.len())
        };
        assert_eq!(readers(1), Some(0), "the oldest read no longer counts");
        assert_eq!(readers(2), Some(1));
        assert_eq!(readers(READS_PER_LISTENER as u32 + 1), Some(1));

        service.forget_reads(9);
        service.note_reader_if(9, "acct", &watch_key(2).1, 2, || false);
        assert_eq!(
            readers(2),
            Some(0),
            "a replaced engine cannot resume a watch"
        );
        service.note_reader_if(9, "acct", &watch_key(2).1, 2, || true);
        assert_eq!(readers(2), Some(1), "the new engine may subscribe");

        drop(listener);
        let live = service.listeners.lock().unwrap().live.clone();
        let mut watches = service.watches.write().unwrap();
        take_due(&mut watches, Instant::now() + WATCH_IDLE_TTL, &live);
        assert!(
            watches.is_empty(),
            "nobody listens once the connection closed"
        );
    }

    #[tokio::test]
    async fn removing_an_account_ends_its_watches() {
        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open(dir.path()).unwrap();
        service.shutdown();
        let account = ForgeAccount {
            account_id: "acct".into(),
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        service.accounts.write().unwrap().push(account.clone());
        let (_, repo, number) = watch_key(7);
        service.watch("acct", &repo, number);
        service.watch("other", &repo, number);
        let _listener = service.listen(19);
        service.note_reader_if(19, "acct", &repo, number, || true);
        assert!(service.has_reader(19, "acct", &repo, number));
        assert!(!service.has_reader(19, "other", &repo, number));
        let permission = service.open_permission(&account);
        permission.check().unwrap();
        service
            .remove_account_with("acct", || {
                assert!(service.accounts.try_read().unwrap().is_empty());
                assert!(permission.check().is_err());
            })
            .expect("remove");
        assert!(permission.check().is_err());
        let mut other = account.clone();
        other.account_id = "other".into();
        service.accounts.write().unwrap().push(other);
        assert_eq!(
            service.open_account(&repo, None).unwrap().account_id,
            "other"
        );
        assert!(service.open_account(&repo, Some(account)).is_err());
        assert_eq!(
            service.watched_prs(),
            vec![("other".to_owned(), repo, number)]
        );
    }

    #[tokio::test]
    async fn failed_account_setup_leaves_no_account_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open(dir.path()).unwrap();
        service.shutdown();
        std::fs::create_dir(&service.accounts_path).unwrap();
        let account = ForgeAccount {
            account_id: "failed".into(),
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        assert!(service.insert_account(account).is_err());
        assert!(service.list_accounts().0.is_empty());
    }

    #[test]
    fn checks_signature_changes_when_an_expected_check_reports_queued() {
        let (_, repo, number) = watch_key(7);
        let mut checks = rein_forge::finish_checks(
            &repo,
            number,
            "sha".into(),
            vec![rein_protocol::ForgeCheck {
                name: "ci".into(),
                status: rein_protocol::ForgeCheckStatus::Queued,
                details_url: None,
                description: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                required: Some(true),
                expected: Some(true),
            }],
        );
        let now = Instant::now();
        let mut watch = WatchState::new(now);
        watch.observed(&checks, now);
        assert!(watch.pending_head.is_none());
        let expected = checks_signature(&checks);
        checks.checks[0].expected = None;
        assert_ne!(expected, checks_signature(&checks));
        watch.observed(&checks, now);
        assert_eq!(watch.pending_head, Some(("sha".into(), now)));
    }

    #[test]
    fn checks_signature_tracks_statuses() {
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "o".into(),
            repo: "r".into(),
        };
        let checks = rein_forge::finish_checks(&repo, 1, "sha".into(), Vec::new());
        let first = checks_signature(&checks);
        let mut changed = checks.clone();
        changed.checks.push(rein_protocol::ForgeCheck {
            name: "ci".into(),
            status: rein_protocol::ForgeCheckStatus::Failure,
            details_url: None,
            description: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            required: None,
            expected: None,
        });
        let second = checks_signature(&changed);
        assert_ne!(first, second);
    }

    #[test]
    fn bitbucket_auth_scheme_is_chosen_from_the_username() {
        use rein_protocol::ForgeCredentialSource as Source;
        assert_eq!(
            bitbucket_auth_source(ForgeKind::Bitbucket, Source::Pat, Some("alice".into())),
            (Source::BitbucketApiToken, Some("alice".into()))
        );
        assert_eq!(
            bitbucket_auth_source(ForgeKind::Bitbucket, Source::Pat, None),
            (Source::BitbucketAccessToken, None)
        );
        // Other forges keep the source the client sent.
        assert_eq!(
            bitbucket_auth_source(ForgeKind::GitHub, Source::Pat, Some("alice".into())),
            (Source::Pat, Some("alice".into()))
        );
    }

    #[tokio::test]
    async fn a_repository_token_is_validated_against_the_repository_hint() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Both account endpoints reject a repository access token; only the
        // repository it was granted for can prove it.
        let server = MockServer::start().await;
        for endpoint in ["/2.0/user", "/2.0/user/workspaces"] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                    "type": "error",
                    "error": {"message": "Unauthorized"}
                })))
                .mount(&server)
                .await;
        }
        use std::sync::atomic::{AtomicBool, Ordering};
        let revoked = Arc::new(AtomicBool::new(false));
        let revoke = revoked.clone();
        Mock::given(method("GET"))
            .and(path("/2.0/repositories/acme/widget"))
            .respond_with(move |_: &wiremock::Request| {
                revoke.store(true, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(json!({
                    "type": "repository",
                    "name": "widget",
                    "full_name": "acme/widget"
                }))
            })
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let service = ForgeService::open(dir.path()).unwrap();
        service.shutdown();
        let repo = ForgeRepoRef {
            forge: ForgeKind::Bitbucket,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let account = ForgeAccount {
            account_id: "acct_repo_token".into(),
            forge: ForgeKind::Bitbucket,
            base_url: server.uri(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::BitbucketAccessToken,
            created_at: Utc::now(),
        };
        let client: Arc<dyn Forge> = Arc::new(
            rein_forge::BitbucketClient::new(&server.uri(), "ATBB-repo", None, 120).unwrap(),
        );
        // Lose the grant while the last validation request is in flight.
        // The next caller is local, with no such restriction.
        let grant = crate::server::Permission::new(move || {
            if revoked.load(Ordering::SeqCst) {
                Err(ProtoError::plain(ProtoErrorCode::Forbidden, "revoked"))
            } else {
                Ok(())
            }
        });
        let refused = crate::server::checked_task(
            Some(grant),
            service.finish_add_account(account.clone(), "ATBB-repo", client.clone(), Some(&repo)),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            refused,
            ForgeServiceError::Forge(ForgeError::Conflict(_))
        ));
        assert!(service.list_accounts().0.is_empty());
        let saved = service
            .finish_add_account(account, "ATBB-repo", client, Some(&repo))
            .await
            .unwrap();
        assert_eq!(saved.username, None, "a username would select Basic auth");
        assert!(
            service
                .list_accounts()
                .0
                .iter()
                .any(|account| account.account_id == "acct_repo_token")
        );
        let paths: Vec<String> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect();
        assert!(paths.iter().any(|path| path == "/2.0/user"), "{paths:?}");
        assert!(
            paths
                .iter()
                .any(|path| path == "/2.0/repositories/acme/widget"),
            "{paths:?}"
        );
        // Leave no stored credential behind in the developer's keychain.
        service.remove_account("acct_repo_token").unwrap();
    }

    #[test]
    fn default_collection_remote_finds_the_plain_account() {
        let account = ForgeAccount {
            account_id: "acct_azure".into(),
            forge: ForgeKind::AzureDevOps,
            base_url: "https://acme.visualstudio.com".into(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        let repo = ForgeRepoRef {
            forge: ForgeKind::AzureDevOps,
            base_url: "https://acme.visualstudio.com/DefaultCollection".into(),
            owner: "platform".into(),
            repo: "widget".into(),
        };
        assert!(account_matches_repo(&account, &repo));
        let reversed = ForgeAccount {
            base_url: repo.base_url.clone(),
            ..account.clone()
        };
        let plain = ForgeRepoRef {
            base_url: account.base_url.clone(),
            ..repo.clone()
        };
        assert!(account_matches_repo(&reversed, &plain));

        // Another organization is still a different account.
        let other = ForgeRepoRef {
            base_url: "https://other.visualstudio.com".into(),
            ..repo
        };
        assert!(!account_matches_repo(&account, &other));
    }

    #[test]
    fn a_pull_request_opens_only_on_a_repository_the_checkout_has() {
        let remote = |name: &str, owner: &str| ForgeRemote {
            remote: name.into(),
            repo: ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: owner.into(),
                repo: "widget".into(),
            },
            url: format!("https://github.com/{owner}/widget.git"),
        };
        let remotes = || vec![remote("origin", "alice"), remote("upstream", "acme")];

        let first = remote_to_open_on(remotes(), None).unwrap();
        assert_eq!(first.remote, "origin");
        let named = remote_to_open_on(remotes(), Some(&remote("", "Acme").repo)).unwrap();
        assert_eq!(named.remote, "upstream");

        let foreign = remote_to_open_on(remotes(), Some(&remote("", "other").repo)).unwrap_err();
        assert!(matches!(foreign, ForgeError::InvalidRequest(_)));
        let message = foreign.to_string();
        assert!(message.contains("alice/widget"), "{message}");
        assert!(message.contains("other/widget"), "{message}");

        let none = remote_to_open_on(Vec::new(), None).unwrap_err();
        assert!(matches!(none, ForgeError::NotConfigured(_)));
    }

    /// The refusal comes before the push: the checkout's branch never reaches
    /// a remote for a pull request on some other project.
    #[tokio::test]
    async fn a_pull_request_on_a_foreign_repository_pushes_nothing() {
        use crate::harnesses::StaticHarnessCatalog;
        use crate::threads::ThreadManagerOptions;
        use rein_protocol::{HarnessKind, HostId};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // github.com is a local server here, with an account: nothing but the
        // refusal stands between the request and a push.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "number": 42,
                "title": "Fix",
                "state": "open",
                "draft": false,
                "user": {"login": "alice"},
                "head": {"ref": "feature", "sha": "abc123"},
                "base": {"ref": "main", "sha": "def456"},
                "updated_at": "2024-05-01T12:00:00Z",
                "html_url": "https://github.com/acme/widget/pull/42",
                "body": "",
            })))
            .mount(&server)
            .await;
        let data = tempfile::tempdir().expect("data dir");
        std::fs::write(
            data.path().join(HOSTS_FILE),
            json!({
                "hosts": [{"host": "github.com", "forge": "github", "base_url": server.uri()}]
            })
            .to_string(),
        )
        .expect("hosts");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();
        service
            .tokens
            .save("acct_pat", &format!("tok-{}", "pat"))
            .expect("save");
        service
            .insert_account(ForgeAccount {
                account_id: "acct_pat".into(),
                forge: ForgeKind::GitHub,
                base_url: server.uri(),
                username: Some("alice".into()),
                display_name: None,
                scopes: Vec::new(),
                source: ForgeCredentialSource::Pat,
                created_at: Utc::now(),
            })
            .expect("insert");
        let repo_dir = tempfile::tempdir().expect("repo");
        let bare = tempfile::tempdir().expect("bare");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_dir.path())
                .args(args)
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let bare_path = bare.path().display().to_string();
        git(&["init", "--bare", "-b", "main", &bare_path]);
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "rein test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        // Only pushes go to the local repository: a rewrite of the fetch URL
        // too would leave no remote that names a forge.
        git(&[
            "remote",
            "set-url",
            "--push",
            "origin",
            &format!("file://{bare_path}"),
        ]);
        git(&["commit", "--allow-empty", "-m", "Initial commit"]);
        git(&["switch", "-c", "feature"]);

        let host = HostId::new("host_test");
        let journal = Arc::new(
            crate::journal::SqliteJournal::in_memory()
                .await
                .expect("journal"),
        );
        let manager = Arc::new(
            ThreadManager::open(
                journal.clone(),
                Arc::new(StaticHarnessCatalog::with(Arc::new(
                    rein_harness::FakeHarness::new(),
                ))),
                host.clone(),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("manager"),
        );
        let thread = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: repo_dir.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "first".into(),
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
            .expect("create");

        let open_on = |owner: &str, repo: &str| {
            let repo = ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: server.uri(),
                owner: owner.into(),
                repo: repo.into(),
            };
            service.open_pr(
                &manager,
                &thread.thread_id,
                Some(repo),
                "Fix",
                "",
                "main",
                false,
                None,
                false,
                true,
            )
        };
        let pushed = || {
            let refs = std::process::Command::new("git")
                .args([
                    "--git-dir",
                    &bare_path,
                    "for-each-ref",
                    "--format=%(refname)",
                ])
                .output()
                .expect("for-each-ref");
            assert!(refs.status.success());
            String::from_utf8_lossy(&refs.stdout).trim().to_owned()
        };

        let reads = journal.whole_thread_reads();
        let workspaces = futures::future::join_all(
            (0..10).map(|_| crate::git_actions::workspace(&manager, &thread.thread_id)),
        )
        .await;
        for workspace in workspaces {
            assert_eq!(workspace.unwrap(), repo_dir.path());
        }
        let error = open_on("other", "project")
            .await
            .expect_err("another project's repository");
        assert!(
            matches!(
                error,
                ForgeServiceError::Forge(ForgeError::InvalidRequest(_))
            ),
            "{error}"
        );
        assert_eq!(pushed(), "", "nothing was pushed");
        let requests = server.received_requests().await.expect("requests");
        assert!(requests.is_empty(), "the forge was not asked");

        // The same call on the checkout's own repository does push, so the
        // empty remote above is the refusal's doing.
        open_on("acme", "widget").await.expect("open");
        assert_eq!(pushed(), "refs/heads/feature");
        assert_eq!(journal.whole_thread_reads(), reads);
        manager.shutdown().await;
    }

    #[test]
    fn service_error_maps_to_protocol_codes() {
        let error = ForgeServiceError::Forge(ForgeError::RateLimited {
            forge: ForgeKind::GitHub,
            retry_after_secs: Some(30),
            retry_at: None,
            message: "slow down".into(),
        });
        assert_eq!(error.into_proto().code, ProtoErrorCode::RateLimited);
        let unanswered = ForgeServiceError::Forge(ForgeError::Unanswered("no reply".into()));
        assert_eq!(
            unanswered.into_proto().code,
            ProtoErrorCode::DeliveryUnclear
        );
    }

    #[tokio::test]
    async fn opening_a_pull_request_pushes_the_branch_first_and_honours_draft() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();

        // A real repository whose origin is a local bare remote, rewritten
        // from the GitHub URL so the push never leaves the machine.
        let repo_dir = tempfile::tempdir().expect("repo");
        let bare = tempfile::tempdir().expect("bare");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_dir.path())
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let bare_git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(bare.path())
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let status = std::process::Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(bare.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .status()
            .expect("init bare");
        assert!(status.success());
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "rein test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        git(&[
            "config",
            &format!("url.file://{}.insteadOf", bare.path().display()),
            "https://github.com/acme/widget.git",
        ]);
        std::fs::write(repo_dir.path().join("a.txt"), "one\n").expect("write");
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "Initial commit"]);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "number": 42,
                "title": "Fix the widget",
                "state": "open",
                "draft": true,
                "user": {"login": "alice"},
                "head": {"ref": "main", "sha": "abc123"},
                "base": {"ref": "main", "sha": "def456"},
                "updated_at": "2024-05-01T12:00:00Z",
                "html_url": "https://github.com/acme/widget/pull/42",
                "body": "Fixes the widget.",
            })))
            .mount(&server)
            .await;

        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");
        // The remote has no branch before the call: the daemon pushes first.
        let before = std::process::Command::new("git")
            .args([
                "--git-dir",
                bare.path().to_str().unwrap(),
                "rev-parse",
                "--verify",
                "main",
            ])
            .output()
            .expect("rev-parse");
        assert!(!before.status.success(), "the remote started without main");

        let pr = service
            .open_pr_in(
                repo_dir.path(),
                repo,
                "origin",
                "Fix the widget",
                "Fixes the widget.",
                "main",
                true,
                &client,
                None,
            )
            .await
            .expect("open");
        assert_eq!(pr.summary.number, 42);
        assert_eq!(
            bare_git(&["rev-parse", "main"]),
            git(&["rev-parse", "HEAD"]),
            "the branch reached the remote before the forge was asked"
        );
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = requests[0].body_json().expect("json");
        assert_eq!(body["draft"], true);
        assert_eq!(body["head"], "main");
    }

    /// The git button's one-click chain, step by step against a real
    /// repository and a fake forge: the status it decides from, then commit,
    /// push with an upstream, and open. A forge that refuses the request
    /// leaves the commit and the push in place and says why.
    #[tokio::test]
    async fn the_one_click_chain_commits_pushes_and_opens_from_a_dirty_branch() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();

        let repo_dir = tempfile::tempdir().expect("repo");
        let bare = tempfile::tempdir().expect("bare");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_dir.path())
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let bare_head = |name: &str| {
            let output = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(bare.path())
                .args(["rev-parse", "--verify", "--quiet", name])
                .output()
                .expect("rev-parse");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        assert!(
            std::process::Command::new("git")
                .args(["init", "--bare", "-b", "main"])
                .arg(bare.path())
                .status()
                .expect("init bare")
                .success()
        );
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "rein test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        git(&[
            "config",
            &format!("url.file://{}.insteadOf", bare.path().display()),
            "https://github.com/acme/widget.git",
        ]);
        std::fs::write(repo_dir.path().join("a.txt"), "one\n").expect("write");
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "Initial commit"]);
        git(&["push", "-u", "origin", "main"]);
        git(&["switch", "-c", "feature/widget"]);
        std::fs::write(repo_dir.path().join("a.txt"), "two\n").expect("write");
        std::fs::write(repo_dir.path().join("new.txt"), "new\n").expect("write");

        // What the button decides from: a dirty branch with no upstream, a
        // remote to push to, and nothing ahead of main yet.
        let status = crate::git_actions::status_blocking(repo_dir.path()).expect("status");
        assert!(status.is_dirty());
        assert_eq!(status.upstream, None);
        let target = status.push_target.clone().expect("a push target");
        assert_eq!(target.remote, "origin");
        assert_eq!(status.default_branch.as_deref(), Some("main"));
        assert_eq!(target.ahead_of_default, Some(0));

        // Commit everything, as the button does (tracked and new files).
        let committed =
            crate::git_actions::commit_blocking(repo_dir.path(), "Grow the widget", true, None)
                .expect("commit");
        assert_eq!(committed.subject, "Grow the widget");
        assert!(!committed.status.is_dirty());
        assert_eq!(
            committed
                .status
                .push_target
                .as_ref()
                .and_then(|target| target.ahead_of_default),
            Some(1)
        );

        // Push with an upstream.
        let pushed = crate::git_actions::push_blocking(repo_dir.path(), true).expect("push");
        assert_eq!(pushed.remote_branch, "origin/feature/widget");
        assert_eq!(
            pushed.status.upstream.as_deref(),
            Some("origin/feature/widget")
        );
        assert_eq!(pushed.status.ahead, 0);
        assert_eq!(bare_head("feature/widget"), committed.commit);

        // A forge that refuses: the commit and push stay, and the reason is
        // the forge's own.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(ResponseTemplate::new(422).set_body_json(json!({
                "message": "Validation Failed",
                "errors": [{"message": "A pull request already exists for acme:feature/widget."}],
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "number": 7,
                "title": "Grow the widget",
                "state": "open",
                "draft": false,
                "user": {"login": "alice"},
                "head": {"ref": "feature/widget", "sha": committed.commit},
                "base": {"ref": "main", "sha": "def456"},
                "updated_at": "2024-05-01T12:00:00Z",
                "html_url": "https://github.com/acme/widget/pull/7",
                "body": "Grows the widget.",
            })))
            .mount(&server)
            .await;
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");
        let refused = service
            .open_pr_in(
                repo_dir.path(),
                repo.clone(),
                "origin",
                "Grow the widget",
                "Grows the widget.",
                "main",
                false,
                &client,
                None,
            )
            .await
            .expect_err("the forge refused");
        assert!(
            refused.to_string().contains("already exists")
                || refused.to_string().contains("Validation Failed"),
            "the forge's reason is kept: {refused}"
        );
        assert_eq!(
            bare_head("feature/widget"),
            committed.commit,
            "the pushed commit is left as it was"
        );

        // Trying again opens it; the branch is already on the remote, so the
        // forge is the only thing asked.
        let pr = service
            .open_pr_in(
                repo_dir.path(),
                repo,
                "origin",
                "Grow the widget",
                "Grows the widget.",
                "main",
                false,
                &client,
                None,
            )
            .await
            .expect("open");
        assert_eq!(pr.summary.number, 7);
        let requests = server.received_requests().await.expect("requests");
        let last: serde_json::Value = requests
            .last()
            .expect("a request")
            .body_json()
            .expect("json");
        assert_eq!(last["head"], "feature/widget");
        assert_eq!(last["base"], "main");
    }

    /// A fork's checkout has `upstream` pointing at the parent. Only the
    /// designated remote (`origin`) is a write target; a write aimed at the
    /// parent's repository is refused before a forge client is built.
    #[tokio::test]
    async fn only_the_projects_designated_remote_is_a_write_target() {
        let repo_dir = tempfile::tempdir().expect("repo");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_dir.path())
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        git(&[
            "remote",
            "add",
            "upstream",
            "https://github.com/parent/widget.git",
        ]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);

        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();
        let projects = vec![rein_protocol::Project {
            id: "proj_1".into(),
            host: rein_protocol::HostId::new("host_local"),
            path: repo_dir.path().to_string_lossy().into_owned(),
            name: "widget".into(),
            created_at: Utc::now(),
            git: true,
            repo: None,
        }];
        let repo = |owner: &str| ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: owner.into(),
            repo: "widget".into(),
        };
        assert!(service.repo_is_designated(&projects, &repo("acme")).await);
        assert!(!service.repo_is_designated(&projects, &repo("parent")).await);
        // Reads may still answer from the brief cache, but the write answer
        // follows the checkouts: a removed project stops authorising at once.
        assert!(
            service.repo_is_designated(&[], &repo("acme")).await,
            "a read reuses the positive answer"
        );
        assert!(
            !service.repo_is_designated_fresh(&[], &repo("acme")).await,
            "a write does not"
        );
    }

    #[tokio::test]
    async fn each_issue_write_leaves_exactly_one_audit_entry() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "login": "alice"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/issues/4/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 11,
                "user": {"login": "alice"},
                "body": "hi",
                "created_at": "2026-01-01T00:00:00Z"
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v3/repos/acme/widget/issues/4"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number": 4,
                "title": "New title",
                "state": "open",
                "user": {"login": "alice"},
                "updated_at": "2026-01-01T00:00:00Z",
                "html_url": "https://github.com/acme/widget/issues/4"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/issues/4/timeline"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(dir.path()).expect("forge service");
        service.shutdown();
        let account = ForgeAccount {
            account_id: "acct_audit".into(),
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            username: None,
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        let client: Arc<dyn Forge> =
            Arc::new(rein_forge::GitHubClient::new(&server.uri(), "fixture-token", 120).unwrap());
        service
            .finish_add_account(account, "fixture-token", client, None)
            .await
            .expect("store the account");
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        service
            .comment_issue(Some("acct_audit"), &repo, 4, "hi")
            .await
            .expect("comment");
        service
            .update_issue(
                Some("acct_audit"),
                &repo,
                4,
                &rein_protocol::issues::ForgeIssueUpdate {
                    title: Some("New title".into()),
                    ..rein_protocol::issues::ForgeIssueUpdate::default()
                },
            )
            .await
            .expect("update");

        let trail = std::fs::read_to_string(dir.path().join(AUDIT_FILE)).expect("audit trail");
        let entries = trail
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("entry"))
            .collect::<Vec<_>>();
        for action in ["issue.comment", "issue.updated"] {
            assert_eq!(
                entries
                    .iter()
                    .filter(|entry| entry["action"] == action)
                    .count(),
                1,
                "exactly one {action} entry: {trail}"
            );
        }
    }

    /// A service with a GitHub account at a mock that serves PR #7 of
    /// `acme/widget`, open at `head`.
    pub(crate) async fn service_with_pr(
        head: &str,
    ) -> (
        wiremock::MockServer,
        tempfile::TempDir,
        Arc<ForgeService>,
        ForgeRepoRef,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let api = "/api/v3/repos/acme/widget";
        for (route, body) in [
            ("/api/v3/user".to_owned(), json!({"login": "bob"})),
            (
                api.to_owned(),
                json!({"private": false, "permissions": {"push": true}}),
            ),
            (format!("{api}/pulls/7/reviews"), json!([])),
            (
                format!("{api}/pulls/7"),
                json!({
                    "number": 7,
                    "title": "Fix the widget",
                    "state": "open",
                    "user": {"login": "alice"},
                    "head": {
                        "ref": "alice/fix", "sha": head, "repo": {"full_name": "alice/widget"}
                    },
                    "base": {"ref": "main", "sha": "bbbb"},
                    "mergeable": true,
                    "mergeable_state": "clean",
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-02T00:00:00Z",
                    "html_url": "https://github.com/acme/widget/pull/7"
                }),
            ),
            (format!("{api}/issues/7/comments"), json!([])),
            (format!("{api}/pulls/7/comments"), json!([])),
            (
                format!("{api}/commits/{head}/check-runs"),
                json!({"total_count": 0, "check_runs": []}),
            ),
            (
                format!("{api}/commits/{head}/status"),
                json!({"total_count": 0, "statuses": []}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(route.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        Mock::given(method("PUT"))
            .and(path(format!("{api}/pulls/7/merge")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"merged": true})))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().expect("data dir");
        std::fs::write(
            dir.path().join(HOSTS_FILE),
            json!({"hosts": [
                {"host": "forge.test", "forge": "github", "base_url": server.uri()}
            ]})
            .to_string(),
        )
        .expect("hosts file");
        let service = ForgeService::open(dir.path()).expect("forge service");
        service.shutdown();
        let client: Arc<dyn Forge> =
            Arc::new(rein_forge::GitHubClient::new(&server.uri(), "fixture-token", 600).unwrap());
        service
            .finish_add_account(
                ForgeAccount {
                    account_id: "acct_pr".into(),
                    forge: ForgeKind::GitHub,
                    base_url: server.uri(),
                    username: None,
                    display_name: None,
                    scopes: Vec::new(),
                    source: ForgeCredentialSource::Pat,
                    created_at: Utc::now(),
                },
                "fixture-token",
                client,
                None,
            )
            .await
            .expect("store the account");
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        (server, dir, service, repo)
    }

    #[tokio::test]
    async fn every_action_on_a_pull_request_is_audited_with_its_commit() {
        let head = "aaaa1111bbbb2222cccc3333dddd4444eeee5555";
        let (server, dir, service, repo) = service_with_pr(head).await;
        let merge = ForgePrAction::Merge {
            method: rein_protocol::ForgeMergeMethod::Squash,
        };
        service
            .act_on_pr(None, &repo, 7, head, &merge)
            .await
            .expect("merge");
        let stale = "ffff1111bbbb2222cccc3333dddd4444eeee5555";
        let error = service
            .act_on_pr(None, &repo, 7, stale, &ForgePrAction::Close)
            .await
            .expect_err("the head moved")
            .into_proto();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(
            error.message.contains("new commits were pushed"),
            "{error:?}"
        );

        let trail = std::fs::read_to_string(dir.path().join(AUDIT_FILE)).expect("audit trail");
        let entries: Vec<serde_json::Value> = trail
            .lines()
            .map(|line| serde_json::from_str(line).expect("entry"))
            // Adding the account is on the trail too.
            .filter(|entry: &serde_json::Value| entry["number"] == 7)
            .collect();
        assert_eq!(entries.len(), 2, "{trail}");
        assert_eq!(entries[0]["action"], "pr.merge");
        assert_eq!(entries[0]["account"], "acct_pr");
        assert_eq!(
            entries[0]["metadata"],
            json!({"method": "squash", "head": head, "outcome": "done"})
        );
        assert_eq!(entries[1]["action"], "pr.close");
        assert_eq!(entries[1]["metadata"]["outcome"], "refused");
        let writes = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| {
                request.method.as_str() == "PUT" || request.method.as_str() == "PATCH"
            })
            .count();
        assert_eq!(writes, 1, "the refused close sent nothing");
    }

    /// `unknown` is said only of a write that may have gone through.
    #[tokio::test]
    async fn the_trail_tells_a_lost_answer_from_a_request_never_sent() {
        use wiremock::matchers::method;
        use wiremock::{Mock, ResponseTemplate};

        let head = "aaaa1111bbbb2222cccc3333dddd4444eeee5555";
        let (server, dir, service, repo) = service_with_pr(head).await;
        for (failing, expected) in [("PATCH", "unknown"), ("GET", "not_sent")] {
            Mock::given(method(failing))
                .respond_with(ResponseTemplate::new(502))
                .with_priority(1)
                .mount(&server)
                .await;
            let result = service
                .act_on_pr(None, &repo, 7, head, &ForgePrAction::Close)
                .await;
            assert_eq!(action_outcome(&result), expected);
            let trail = std::fs::read_to_string(dir.path().join(AUDIT_FILE)).expect("trail");
            let last: serde_json::Value =
                serde_json::from_str(trail.lines().last().expect("a line")).expect("entry");
            assert_eq!(last["metadata"]["outcome"], expected);
        }
    }

    #[tokio::test]
    async fn a_start_on_a_pull_request_needs_its_repository_and_the_seen_commit() {
        let head = "aaaa1111bbbb2222cccc3333dddd4444eeee5555";
        let (_server, _dir, service, repo) = service_with_pr(head).await;
        let checkout = tempfile::tempdir().expect("checkout");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(checkout.path())
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        let workspace = checkout.path().to_str().expect("path");
        let elsewhere = service
            .prepare_pr_start(workspace, None, &repo, 7, head)
            .await
            .expect_err("no remote for it");
        assert!(
            elsewhere.to_string().contains("no remote for acme/widget"),
            "{elsewhere}"
        );

        git(&[
            "remote",
            "add",
            "upstream",
            "https://forge.test/acme/widget.git",
        ]);
        let start = service
            .prepare_pr_start(workspace, None, &repo, 7, head)
            .await
            .expect("start");
        assert_eq!(start.base.remote, "upstream");
        assert_eq!(start.base.head_ref, "refs/pull/7/head");
        assert!(start.base.fork, "alice/widget is a fork");
        assert!(start.context.contains("Fix the widget"));
    }

    /// The forge call gets whatever is left of the open's budget, including
    /// its rate-limit wait: a wait the budget cannot cover fails before the
    /// shared deadline instead of sleeping through it.
    #[tokio::test]
    async fn a_rate_limited_forge_call_fails_before_the_shared_deadline() {
        use rein_forge::ForgeError;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();

        let repo_dir = tempfile::tempdir().expect("repo");
        let bare = tempfile::tempdir().expect("bare");
        let bare_init = std::process::Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(bare.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .status()
            .expect("init bare");
        assert!(bare_init.success());
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_dir.path())
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "rein test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ]);
        git(&[
            "config",
            &format!("url.file://{}.insteadOf", bare.path().display()),
            "https://github.com/acme/widget.git",
        ]);
        std::fs::write(repo_dir.path().join("a.txt"), "one\n").expect("write");
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "Initial commit"]);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v3/repos/acme/widget/pulls"))
            .respond_with(ResponseTemplate::new(429).append_header("retry-after", "10"))
            .mount(&server)
            .await;
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let client = rein_forge::GitHubClient::new(&server.uri(), "", 120).expect("client");

        // The first open reaches the forge, which says how long to wait.
        let error = service
            .open_pr_in(
                repo_dir.path(),
                repo.clone(),
                "origin",
                "Fix the widget",
                "Fixes the widget.",
                "main",
                false,
                &client,
                None,
            )
            .await
            .expect_err("429");
        assert!(
            matches!(
                error,
                ForgeServiceError::Forge(ForgeError::RateLimited { .. })
            ),
            "{error:?}"
        );

        // A one-second deadline cannot cover the ten-second wait, so the forge
        // call refuses it at once rather than sleeping into the caller's wait.
        let started = std::time::Instant::now();
        let error = service
            .open_pr_until(
                repo_dir.path(),
                repo,
                "origin",
                None,
                None,
                "Fix the widget",
                "Fixes the widget.",
                "main",
                false,
                &client,
                None,
                crate::git_actions::Deadline::after(Duration::from_secs(1)),
            )
            .await
            .expect_err("rate limited");
        assert!(
            matches!(
                error,
                ForgeServiceError::Forge(ForgeError::RateLimited { .. })
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("try again in"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the forge call slept instead of failing fast: {:?}",
            started.elapsed()
        );
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1, "the second call never reached the forge");
    }

    // -----------------------------------------------------------------------
    // Re-reading a CLI token after a 401
    // -----------------------------------------------------------------------

    /// Answers with `body` only to `Bearer <accepted>`, else `401`.
    struct TokenGate {
        accepted: Arc<Mutex<String>>,
        body: serde_json::Value,
    }

    impl wiremock::Respond for TokenGate {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            let expected = format!("Bearer {}", self.accepted.lock().unwrap());
            let sent = request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            if sent == expected {
                wiremock::ResponseTemplate::new(200).set_body_json(self.body.clone())
            } else {
                wiremock::ResponseTemplate::new(401)
                    .set_body_json(json!({"message": "Bad credentials"}))
            }
        }
    }

    /// `/user` names whoever a token belongs to.
    struct Viewer(HashMap<String, String>);

    impl wiremock::Respond for Viewer {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            let sent = request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .unwrap_or_default();
            match self.0.get(sent) {
                Some(login) => wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"login": login, "name": login})),
                None => wiremock::ResponseTemplate::new(401),
            }
        }
    }

    /// A CLI stand-in that hands out `next` and counts its runs.
    fn counting_importer(
        next: Arc<Mutex<String>>,
        runs: Arc<std::sync::atomic::AtomicUsize>,
    ) -> CliImporter {
        Arc::new(move |_source, _base| {
            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let token = next.lock().unwrap().clone();
            Box::pin(async move { Ok(token) })
        })
    }

    struct CliFixture {
        _data: tempfile::TempDir,
        service: Arc<ForgeService>,
        server: wiremock::MockServer,
        repo: ForgeRepoRef,
        accepted: Arc<Mutex<String>>,
        next: Arc<Mutex<String>>,
        runs: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl CliFixture {
        async fn new(source: ForgeCredentialSource) -> Self {
            use wiremock::matchers::{method, path};
            let data = tempfile::tempdir().expect("data dir");
            let service = ForgeService::open(data.path()).expect("forge service");
            service.shutdown();
            let server = wiremock::MockServer::start().await;
            let accepted = Arc::new(Mutex::new(format!("tok-{}", "fresh")));
            let next = Arc::new(Mutex::new(accepted.lock().unwrap().clone()));
            let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for list in [
                "/api/v3/repos/acme/widget/pulls",
                "/api/v3/repos/acme/widget/issues",
            ] {
                wiremock::Mock::given(method("GET"))
                    .and(path(list))
                    .respond_with(TokenGate {
                        accepted: Arc::clone(&accepted),
                        body: json!([]),
                    })
                    .mount(&server)
                    .await;
            }
            wiremock::Mock::given(method("GET"))
                .and(path("/api/v3/user"))
                .respond_with(Viewer(HashMap::from([
                    (format!("tok-{}", "fresh"), "alice".to_owned()),
                    (format!("tok-{}", "stale"), "alice".to_owned()),
                    (format!("tok-{}", "bobs"), "bob".to_owned()),
                ])))
                .mount(&server)
                .await;
            let account = ForgeAccount {
                account_id: "acct_cli".into(),
                forge: ForgeKind::GitHub,
                base_url: server.uri(),
                username: Some("alice".into()),
                display_name: None,
                scopes: Vec::new(),
                source,
                created_at: Utc::now(),
            };
            service
                .tokens
                .save(&account.account_id, &format!("tok-{}", "stale"))
                .expect("save");
            service.insert_account(account).expect("insert");
            service.set_cli_importer(counting_importer(Arc::clone(&next), Arc::clone(&runs)));
            let repo = ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: server.uri(),
                owner: "acme".into(),
                repo: "widget".into(),
            };
            Self {
                _data: data,
                service,
                server,
                repo,
                accepted,
                next,
                runs,
            }
        }

        fn runs(&self) -> usize {
            self.runs.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn list(&self) -> Result<PrPage, ForgeServiceError> {
            self.service
                .list_prs(Some("acct_cli"), &self.repo, &ForgePrFilter::Open, 1)
                .await
        }

        async fn reads_of(&self, at: &str) -> usize {
            self.server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .filter(|request| request.url.path() == at)
                .count()
        }

        fn stored(&self) -> Option<String> {
            self.service.tokens.load("acct_cli").expect("load")
        }

        fn forget_throttle(&self) {
            self.service.reimports.lock().unwrap().clear();
        }
    }

    #[tokio::test]
    async fn removing_an_account_during_cli_refresh_prevents_reinstalling_it() {
        let fixture = CliFixture::new(ForgeCredentialSource::GhCli).await;
        let pause = Arc::new(tokio::sync::Notify::new());
        let started = Arc::new(tokio::sync::Notify::new());
        let token = fixture.next.lock().unwrap().clone();
        fixture.service.set_cli_importer({
            let pause = pause.clone();
            let started = started.clone();
            Arc::new(move |_, _| {
                let pause = pause.clone();
                let token = token.clone();
                started.notify_one();
                Box::pin(async move {
                    pause.notified().await;
                    Ok(token)
                })
            })
        });
        let remove = async {
            started.notified().await;
            fixture.service.remove_account("acct_cli").unwrap();
            pause.notify_one();
        };
        let (result, ()) = tokio::join!(fixture.list(), remove);
        assert!(result.is_err());
        assert_eq!(fixture.stored(), None);
        assert!(fixture.service.clients.read().unwrap().is_empty());
        assert!(fixture.service.watched_prs().is_empty());
    }

    /// A 401 on an account imported from `gh` reads the CLI once, checks the
    /// new token is the same user's, and retries the call once with it.
    #[tokio::test]
    async fn a_rejected_cli_token_is_read_again_once_and_retried_once() {
        let fixture = CliFixture::new(ForgeCredentialSource::GhCli).await;
        fixture.list().await.expect("retried with the new token");
        assert_eq!(fixture.runs(), 1, "the CLI ran once");
        assert_eq!(
            fixture.reads_of("/api/v3/repos/acme/widget/pulls").await,
            2,
            "one refused call and one retry"
        );
        assert_eq!(fixture.stored().as_deref(), Some("tok-fresh"));

        // The forge refuses this token too, within the minute: the CLI is
        // not run again, and the person is told to sign in.
        *fixture.accepted.lock().unwrap() = format!("tok-{}", "later");
        *fixture.next.lock().unwrap() = format!("tok-{}", "later");
        let error = fixture.list().await.expect_err("refused");
        assert_eq!(fixture.runs(), 1, "no second CLI run within the minute");
        assert!(error.to_string().contains("gh auth login"), "{error}");
        assert_eq!(fixture.stored().as_deref(), Some("tok-fresh"));
    }

    /// The CLI still holds the token the forge refused: nothing changes and
    /// the person is told to sign in with the CLI again.
    #[tokio::test]
    async fn an_unchanged_cli_token_gives_the_login_hint() {
        let fixture = CliFixture::new(ForgeCredentialSource::GhCli).await;
        *fixture.next.lock().unwrap() = format!("tok-{}", "stale");
        let error = fixture.list().await.expect_err("refused");
        assert_eq!(fixture.runs(), 1);
        assert!(error.to_string().contains("gh auth login"), "{error}");
        assert_eq!(
            fixture.reads_of("/api/v3/repos/acme/widget/pulls").await,
            1,
            "no retry with the same token"
        );
    }

    /// Issue reads take the same bounded refresh as PR reads: an issues-only
    /// person with an expired CLI token is not stuck on 401s.
    #[tokio::test]
    async fn an_issue_read_succeeds_after_one_cli_refresh() {
        let fixture = CliFixture::new(ForgeCredentialSource::GhCli).await;
        fixture
            .service
            .list_issues(
                Some("acct_cli"),
                &fixture.repo,
                rein_protocol::ForgeIssueFilter::Open,
                1,
                None,
            )
            .await
            .expect("retried with the new token");
        assert_eq!(fixture.runs(), 1);
        assert_eq!(
            fixture.reads_of("/api/v3/repos/acme/widget/issues").await,
            2
        );
    }

    /// A CLI switched to another user never makes this account act as them.
    #[tokio::test]
    async fn a_cli_token_for_another_user_is_refused() {
        let fixture = CliFixture::new(ForgeCredentialSource::GhCli).await;
        *fixture.accepted.lock().unwrap() = format!("tok-{}", "bobs");
        *fixture.next.lock().unwrap() = format!("tok-{}", "bobs");
        let error = fixture.list().await.expect_err("another user");
        assert_eq!(fixture.runs(), 1);
        assert!(error.to_string().contains("bob"), "{error}");
        assert_eq!(
            fixture.stored().as_deref(),
            Some("tok-stale"),
            "the stored token is untouched"
        );
        assert_eq!(
            fixture.reads_of("/api/v3/repos/acme/widget/pulls").await,
            1,
            "nothing was retried as bob"
        );
        // A later refresh that brings the right user back still works.
        fixture.forget_throttle();
        *fixture.accepted.lock().unwrap() = format!("tok-{}", "fresh");
        *fixture.next.lock().unwrap() = format!("tok-{}", "fresh");
        fixture.list().await.expect("alice again");
        assert_eq!(fixture.stored().as_deref(), Some("tok-fresh"));
    }

    /// A pasted token is never refreshed from a CLI.
    #[tokio::test]
    async fn a_pasted_token_never_runs_a_cli() {
        let fixture = CliFixture::new(ForgeCredentialSource::Pat).await;
        let error = fixture.list().await.expect_err("refused");
        assert_eq!(fixture.runs(), 0);
        assert!(!error.to_string().contains("auth login"), "{error}");
    }

    /// With the window below the background reserve, a quiet read someone
    /// asked for (a manual PR link, a watch's first read) still goes out,
    /// and only a scheduled read marked background is held back.
    #[tokio::test]
    async fn a_quiet_read_is_interactive_below_the_reserve() {
        use wiremock::matchers::{method, path};
        let data = tempfile::tempdir().expect("data dir");
        let service = ForgeService::open(data.path()).expect("forge service");
        service.shutdown();
        let server = wiremock::MockServer::start().await;
        let reset = (Utc::now().timestamp() + 1800).to_string();
        wiremock::Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({
                        "number": 7, "title": "Fix", "state": "open", "draft": false,
                        "user": {"login": "alice"},
                        "head": {"ref": "fix", "sha": "abc123"},
                        "base": {"ref": "main", "sha": "def456"},
                        "updated_at": "2024-05-01T12:00:00Z",
                        "created_at": "2024-05-01T09:00:00Z",
                        "html_url": "https://github.com/acme/widget/pull/7",
                        "body": ""
                    }))
                    .insert_header("x-ratelimit-resource", "core")
                    .insert_header("x-ratelimit-limit", "5000")
                    .insert_header("x-ratelimit-remaining", "100")
                    .insert_header("x-ratelimit-reset", reset.as_str()),
            )
            .mount(&server)
            .await;
        let account = ForgeAccount {
            account_id: "acct_pat".into(),
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            username: Some("alice".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        service
            .tokens
            .save(&account.account_id, &format!("tok-{}", "pat"))
            .expect("save");
        service.insert_account(account).expect("insert");
        let repo = ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let pr_reads = || async {
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .filter(|request| request.url.path() == "/api/v3/repos/acme/widget/pulls/7")
                .count()
        };
        // The first read learns the window is below the reserve.
        service
            .get_pr_quiet(Some("acct_pat"), &repo, 7)
            .await
            .expect("first read");
        // A manual link reads quietly and still goes out.
        service
            .get_pr_quiet(Some("acct_pat"), &repo, 7)
            .await
            .expect("a manual link below the reserve");
        assert_eq!(pr_reads().await, 2);
        // A scheduled read is held back without reaching the forge.
        let error = rein_forge::background(service.get_pr_quiet(Some("acct_pat"), &repo, 7))
            .await
            .expect_err("a scheduled read steps aside");
        assert!(
            matches!(
                error,
                ForgeServiceError::Forge(ForgeError::RateLimited { .. })
            ),
            "{error:?}"
        );
        assert_eq!(pr_reads().await, 2);
    }

    /// The real importer refuses a plain-http address before any CLI runs.
    #[tokio::test]
    async fn the_cli_importer_only_reads_for_an_https_address() {
        let error = read_cli_token(
            ForgeCredentialSource::GhCli,
            "http://ghe.example.invalid".into(),
        )
        .await
        .expect_err("http");
        assert!(error.to_string().contains("https"), "{error}");
    }
}

#[cfg(test)]
mod fork_tests;
