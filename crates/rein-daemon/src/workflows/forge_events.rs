//! Runs that start when someone opens an issue or a pull request.
//!
//! `[trigger] on` names the events and a project folder. The daemon looks at
//! that folder's own repository every minute, with the forge account it
//! already has, so no webhook or tunnel is needed.
//!
//! # What counts as new
//!
//! The first look only notes what is there. Afterwards an item starts a run
//! when its number is above that note, it was opened after the watch began and
//! at most [`CATCH_UP_HOURS`] ago, and it was not dealt with before. An old
//! issue that is edited, commented on or reopened never qualifies. Turning
//! Workflows off, removing the trigger or pointing it at another repository
//! ends the watch; the next one starts with a first look again.
//!
//! # Once per item
//!
//! The run is stored with a key naming the item, and the item is marked as
//! dealt with afterwards. A stop between the two finds the run by its key.
//!
//! # Trust
//!
//! Anyone who may open an issue chooses its text. It becomes the run's payload
//! and nothing else: the payload is marked untrusted, so prompts wrap it as
//! data, and the harness, permission mode, folders and commands come from the
//! definition file alone.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_forge::ForgeError;
use rein_protocol::{
    ForgeIssueFilter, ForgePrFilter, ForgeRepoRef, ThreadId, WorkflowChangeReason,
    WorkflowEventKind, WorkflowEventTrigger, WorkflowTrigger,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::forge::{ForgeService, ForgeServiceError};
use crate::issue_links::IssueLinkService;

use super::definition::{self, Definition, EventTrigger};
use super::store::{RunRow, StoreError};
use super::{MAX_NESTING, StartOptions, WorkflowError, WorkflowService, lock};

/// How often one trigger looks at its repository.
const POLL: Duration = Duration::from_secs(60);
/// The longest pause after looks that keep failing.
const MAX_PAUSE: Duration = Duration::from_secs(30 * 60);
/// The longest pause a forge's rate limit can ask for.
const MAX_LIMIT_PAUSE: Duration = Duration::from_secs(60 * 60);
/// Most list pages one look reads.
const MAX_PAGES: u32 = 5;
/// Most items one look reads in full; the rest wait for the next look.
const MAX_READS: usize = 10;
/// How far a look reaches back past the one before, for clocks that differ
/// and lists that lag.
const OVERLAP_MINUTES: i64 = 10;
/// How old an item may be and still start a run after the computer was off.
const CATCH_UP_HOURS: i64 = 24;
/// Longest body kept in the payload.
const MAX_BODY_BYTES: usize = 64 * 1024;
/// Longest title, name or label kept in the payload.
const MAX_LINE_CHARS: usize = 500;
/// Most labels kept in the payload.
const MAX_LABELS: usize = 50;

/// The repository a trigger watches and the account it reads it with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WatchedRepo {
    /// The repository.
    pub repo: ForgeRepoRef,
    /// The forge account.
    pub account_id: String,
}

impl WatchedRepo {
    /// The repository as the store names it. Owner and name are compared
    /// without case, as the forges do.
    fn key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.repo.forge.display_name(),
            self.repo.base_url.trim_end_matches('/'),
            self.repo.full_name().to_lowercase()
        )
    }
}

/// One row of a list of open items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedItem {
    /// Its number.
    pub number: u32,
    /// Its last change, when the forge reports one.
    pub updated_at: Option<DateTime<Utc>>,
}

/// One page of open items, the most recently changed or opened first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListedPage {
    /// The items.
    pub items: Vec<ListedItem>,
    /// Another page exists.
    pub has_more: bool,
}

/// What only a pull request has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenedBranches {
    /// Source branch.
    pub head: String,
    /// Target branch.
    pub base: String,
    /// Head commit.
    pub head_sha: Option<String>,
    /// Opened as a draft.
    pub draft: bool,
}

/// An issue or pull request as read in full.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenedItem {
    /// Its number.
    pub number: u32,
    /// Title.
    pub title: String,
    /// Description.
    pub body: String,
    /// Who opened it.
    pub author: String,
    /// Its page.
    pub url: String,
    /// Label names.
    pub labels: Vec<String>,
    /// When it was opened. An item without a time never starts a run.
    pub created_at: Option<DateTime<Utc>>,
    /// Set for a pull request.
    pub branches: Option<OpenedBranches>,
}

/// Why a look failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventError {
    /// In plain words.
    pub message: String,
    /// When the forge takes requests again, if it said so.
    pub retry_at: Option<DateTime<Utc>>,
    /// The item is not there.
    pub gone: bool,
}

impl From<StoreError> for EventError {
    fn from(error: StoreError) -> Self {
        Self {
            message: error.to_string(),
            ..Self::default()
        }
    }
}

impl From<ForgeServiceError> for EventError {
    fn from(error: ForgeServiceError) -> Self {
        let retry_at = match &error {
            ForgeServiceError::Forge(ForgeError::RateLimited {
                retry_at,
                retry_after_secs,
                ..
            }) => retry_at.or_else(|| {
                let seconds = i64::try_from((*retry_after_secs)?).ok()?;
                Utc::now().checked_add_signed(chrono::Duration::try_seconds(seconds)?)
            }),
            _ => None,
        };
        Self {
            gone: matches!(&error, ForgeServiceError::Forge(ForgeError::NotFound(_))),
            message: error.to_string(),
            retry_at,
        }
    }
}

type Looked<T> = Result<T, EventError>;

/// Where triggers read repositories. The daemon uses its forge accounts;
/// tests use a fake.
#[async_trait]
pub trait EventSource: Send + Sync {
    /// The repository of a project folder and the account that reads it.
    async fn repository(&self, project: &str, account: Option<&str>) -> Looked<WatchedRepo>;
    /// One page of open items.
    async fn list(
        &self,
        watched: &WatchedRepo,
        event: WorkflowEventKind,
        page: u32,
    ) -> Looked<ListedPage>;
    /// One item in full.
    async fn read(
        &self,
        watched: &WatchedRepo,
        event: WorkflowEventKind,
        number: u32,
    ) -> Looked<OpenedItem>;
}

/// Links the issue that started a run to an agent step's thread.
#[async_trait]
pub trait IssueAttacher: Send + Sync {
    /// Links it. Linking it again changes nothing.
    async fn attach(
        &self,
        thread_id: &ThreadId,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), String>;
}

#[async_trait]
impl IssueAttacher for IssueLinkService {
    async fn attach(
        &self,
        thread_id: &ThreadId,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), String> {
        self.attach_forge_issue(thread_id, account_id, repo, number)
            .await
            .map_err(|error| error.to_string())
    }
}

/// [`EventSource`] over the daemon's forge accounts.
pub struct ForgeEventSource {
    forge: Arc<ForgeService>,
}

impl ForgeEventSource {
    /// Wraps the forge service.
    pub fn new(forge: Arc<ForgeService>) -> Self {
        Self { forge }
    }
}

#[async_trait]
impl EventSource for ForgeEventSource {
    async fn repository(&self, project: &str, account: Option<&str>) -> Looked<WatchedRepo> {
        let fail = |message: String| EventError {
            message,
            ..EventError::default()
        };
        let path = super::expand_home(project);
        let forge = Arc::clone(&self.forge);
        let remotes = tokio::task::spawn_blocking(move || forge.detect_repo(&path))
            .await
            .map_err(|error| fail(error.to_string()))??;
        // The first remote is the project's repository everywhere in rein: a
        // fork's `upstream` is never watched by accident.
        let repo = remotes
            .into_iter()
            .next()
            .map(|remote| remote.repo)
            .ok_or_else(|| fail(format!("{project} has no repository on a known forge.")))?;
        let account_id = match account {
            None => self
                .forge
                .resolve_account_id(None, &repo)
                .map_err(|error| match &error {
                    ForgeServiceError::Forge(ForgeError::InvalidRequest(_)) => fail(format!(
                        "Several accounts can read {}. Set `account` under `[trigger]` to the login to use.",
                        repo.full_name()
                    )),
                    _ => EventError::from(error),
                })?,
            Some(wanted) => self
                .forge
                .list_accounts()
                .0
                .into_iter()
                .filter(|known| {
                    known.account_id == wanted
                        || known
                            .username
                            .as_deref()
                            .is_some_and(|login| login.eq_ignore_ascii_case(wanted))
                })
                .find_map(|known| {
                    self.forge
                        .resolve_account_id(Some(&known.account_id), &repo)
                        .ok()
                })
                .ok_or_else(|| {
                    fail(format!(
                        "No account `{wanted}` in Settings → Source control can read {}.",
                        repo.full_name()
                    ))
                })?,
        };
        Ok(WatchedRepo { repo, account_id })
    }

    async fn list(
        &self,
        watched: &WatchedRepo,
        event: WorkflowEventKind,
        page: u32,
    ) -> Looked<ListedPage> {
        let account = Some(watched.account_id.as_str());
        // Nobody waits for these reads, so they leave the rate limit's
        // reserve to the person.
        Ok(match event {
            WorkflowEventKind::IssueOpened => {
                let listed = rein_forge::background(self.forge.list_issues(
                    account,
                    &watched.repo,
                    ForgeIssueFilter::Open,
                    page,
                    None,
                ))
                .await?;
                ListedPage {
                    items: listed
                        .issues
                        .iter()
                        .map(|issue| ListedItem {
                            number: issue.number,
                            updated_at: issue.updated_at,
                        })
                        .collect(),
                    has_more: listed.has_more,
                }
            }
            WorkflowEventKind::PullRequestOpened => {
                let listed = rein_forge::background(self.forge.list_prs(
                    account,
                    &watched.repo,
                    &ForgePrFilter::Open,
                    page,
                ))
                .await?;
                ListedPage {
                    items: listed
                        .prs
                        .iter()
                        .map(|pr| ListedItem {
                            number: pr.number,
                            updated_at: Some(pr.updated_at),
                        })
                        .collect(),
                    has_more: listed.has_more,
                }
            }
        })
    }

    async fn read(
        &self,
        watched: &WatchedRepo,
        event: WorkflowEventKind,
        number: u32,
    ) -> Looked<OpenedItem> {
        let account = Some(watched.account_id.as_str());
        Ok(match event {
            WorkflowEventKind::IssueOpened => {
                let issue =
                    rein_forge::background(self.forge.get_issue(account, &watched.repo, number))
                        .await?;
                OpenedItem {
                    number: issue.summary.number,
                    title: issue.summary.title,
                    body: issue.body,
                    author: issue.summary.author,
                    url: issue.summary.web_url,
                    labels: issue
                        .summary
                        .labels
                        .into_iter()
                        .map(|label| label.name)
                        .collect(),
                    created_at: issue.created_at,
                    branches: None,
                }
            }
            WorkflowEventKind::PullRequestOpened => {
                let pr =
                    rein_forge::background(self.forge.get_pr_quiet(account, &watched.repo, number))
                        .await?;
                OpenedItem {
                    number: pr.summary.number,
                    title: pr.summary.title,
                    body: pr.body,
                    author: pr.summary.author,
                    url: pr.summary.web_url,
                    labels: pr.labels.into_iter().map(|label| label.name).collect(),
                    created_at: Some(pr.created_at),
                    branches: Some(OpenedBranches {
                        head: pr.summary.head_branch,
                        base: pr.summary.base_branch,
                        head_sha: pr.summary.head_sha,
                        draft: pr.summary.draft,
                    }),
                }
            }
        })
    }
}

/// What the triggers need from the rest of the daemon.
struct Services {
    source: Arc<dyn EventSource>,
    issues: Arc<dyn IssueAttacher>,
}

/// How a trigger's last look went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Status {
    repo: Option<String>,
    error: Option<String>,
}

/// The engine's part of the triggers.
#[derive(Default)]
pub(super) struct ForgeEvents {
    services: OnceLock<Services>,
    wake: Notify,
    task: Mutex<Option<JoinHandle<()>>>,
    status: Mutex<HashMap<(String, WorkflowEventKind), Status>>,
}

impl ForgeEvents {
    /// The definitions or the Labs switch changed: look at new triggers now.
    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Stops looking.
    pub(super) fn stop(&self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

/// One event of one workflow's trigger.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Target {
    workflow: String,
    event: WorkflowEventKind,
    trigger: EventTrigger,
}

/// When each trigger looks next. Kept in memory: a restart looks at once.
#[derive(Default)]
pub(super) struct Plan {
    next: HashMap<Target, (Instant, u32)>,
}

impl Plan {
    fn due(&self, target: &Target) -> bool {
        self.next
            .get(target)
            .is_none_or(|(at, _)| *at <= Instant::now())
    }

    fn looked(&mut self, target: &Target, error: Option<&EventError>) {
        let failures = match error {
            None => 0,
            Some(_) => self
                .next
                .get(target)
                .map_or(1, |(_, failures)| failures.saturating_add(1)),
        };
        let pause = POLL.saturating_mul(1_u32 << failures.min(5)).min(MAX_PAUSE);
        let limit = error
            .and_then(|error| error.retry_at)
            .and_then(|at| (at - Utc::now()).to_std().ok())
            .unwrap_or_default()
            .min(MAX_LIMIT_PAUSE);
        self.next.insert(
            target.clone(),
            (Instant::now() + pause.max(limit), failures),
        );
    }

    fn pause(&self) -> Duration {
        self.next
            .values()
            .map(|(at, _)| at.saturating_duration_since(Instant::now()))
            .min()
            .unwrap_or(POLL)
            .clamp(Duration::from_secs(1), POLL)
    }
}

type Pages = HashMap<(WatchedRepo, WorkflowEventKind, u32), ListedPage>;

/// What became of one new item.
enum Begun {
    /// It has its run.
    Started,
    /// The workflow's queue takes no more runs for now.
    Full,
    /// The workflow changed or was turned off meanwhile.
    Changed,
}

/// The issue in an issue run's payload.
#[derive(Deserialize)]
struct TriggerIssue {
    number: u32,
    account_id: String,
    repository: ForgeRepoRef,
}

/// Outside text for the payload: token-shaped values removed, on one line.
fn line(text: &str) -> String {
    rein_forge::redact(text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LINE_CHARS)
        .collect()
}

/// The same for a body, cut at [`MAX_BODY_BYTES`].
fn body(text: &str) -> String {
    let mut text = rein_forge::redact(text);
    if text.len() > MAX_BODY_BYTES {
        let mut end = MAX_BODY_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The run's `payload.event`.
fn event_payload(watched: &WatchedRepo, event: WorkflowEventKind, item: &OpenedItem) -> Value {
    let mut payload = json!({
        "kind": event.as_str(),
        "number": item.number,
        "title": line(&item.title),
        "body": body(&item.body),
        "author": line(&item.author),
        "url": line(&item.url),
        "labels": item.labels.iter().take(MAX_LABELS).map(|label| line(label)).collect::<Vec<_>>(),
        "created_at": item.created_at,
        "repo": watched.repo.full_name(),
        "repository": watched.repo,
        "account_id": watched.account_id,
    });
    if let Some(branches) = &item.branches {
        payload["head_branch"] = json!(line(&branches.head));
        payload["base_branch"] = json!(line(&branches.base));
        payload["head_sha"] = json!(branches.head_sha.as_deref().map(line));
        payload["draft"] = json!(branches.draft);
    }
    payload
}

impl WorkflowService {
    /// Connects `[trigger] on` to the daemon's forge accounts and issue
    /// links. Call it before [`WorkflowService::start`]; without it those
    /// triggers do nothing.
    pub fn set_forge_events(&self, source: Arc<dyn EventSource>, issues: Arc<dyn IssueAttacher>) {
        let services = Services { source, issues };
        if self.inner.forge_events.services.set(services).is_err() {
            tracing::warn!("workflow repository triggers were already connected");
        }
    }

    /// Starts looking, when the triggers are connected.
    pub(super) fn start_forge_events(&self) {
        let events = &self.inner.forge_events;
        if events.services.get().is_none() {
            return;
        }
        let service = self.clone();
        *lock(&events.task) = Some(tokio::spawn(async move {
            let mut plan = Plan::default();
            while !service.closed() {
                service.check_forge_events(&mut plan).await;
                tokio::select! {
                    _ = tokio::time::sleep(plan.pause()) => {}
                    _ = service.inner.forge_events.wake.notified() => {}
                }
            }
        }));
    }

    /// The wire view of a definition's repository trigger.
    pub(super) fn event_trigger_view(
        &self,
        definition: &Definition,
    ) -> Option<WorkflowEventTrigger> {
        let trigger = definition.trigger.events.as_ref()?;
        let status = lock(&self.inner.forge_events.status);
        let known: Vec<&Status> = trigger
            .kinds
            .iter()
            .filter_map(|event| status.get(&(definition.name.clone(), *event)))
            .collect();
        Some(WorkflowEventTrigger {
            events: trigger.kinds.clone(),
            project: trigger.project.clone(),
            repo: known.iter().find_map(|status| status.repo.clone()),
            error: known.iter().find_map(|status| status.error.clone()),
        })
    }

    /// Looks at every trigger that is due.
    pub(super) async fn check_forge_events(&self, plan: &mut Plan) {
        let Some(services) = self.inner.forge_events.services.get() else {
            return;
        };
        let enabled = self.enabled();
        self.end_stale_watches(enabled).await;
        if !enabled {
            plan.next.clear();
            return;
        }
        let targets: Vec<Target> = lock(&self.inner.defs)
            .values()
            .filter_map(|entry| entry.result.as_ref().ok())
            .filter_map(|definition| Some((definition, definition.trigger.events.as_ref()?)))
            .flat_map(|(definition, trigger)| {
                trigger.kinds.iter().map(move |event| Target {
                    workflow: definition.name.clone(),
                    event: *event,
                    trigger: trigger.clone(),
                })
            })
            .collect();
        plan.next.retain(|target, _| targets.contains(target));
        lock(&self.inner.forge_events.status).retain(|(workflow, event), _| {
            targets
                .iter()
                .any(|target| &target.workflow == workflow && target.event == *event)
        });
        // Workflows on the same repository share the lists of one round.
        let mut pages = Pages::new();
        for target in &targets {
            if self.closed() || !self.enabled() {
                return;
            }
            if !plan.due(target) {
                continue;
            }
            let mut status = Status::default();
            let looked = self
                .check_target(services, target, &mut pages, &mut status)
                .await;
            if let Err(error) = &looked {
                tracing::warn!(workflow = %target.workflow, event = target.event.as_str(), error = %error.message, "a workflow's repository could not be checked");
                status.error = Some(error.message.clone());
            }
            plan.looked(target, looked.as_ref().err());
            let changed = {
                let mut known = lock(&self.inner.forge_events.status);
                known.insert((target.workflow.clone(), target.event), status.clone())
                    != Some(status)
            };
            if changed {
                self.emit(
                    WorkflowChangeReason::Definitions,
                    Some(&target.workflow),
                    None,
                    None,
                );
            }
        }
    }

    /// Ends the watches no file asks for any more, or all of them while
    /// Workflows is off, so a later one starts with a first look instead of
    /// replaying what was opened in between. A file that does not parse right
    /// now keeps its watch.
    async fn end_stale_watches(&self, enabled: bool) {
        let armed = match self.inner.store.armed_events().await {
            Ok(armed) => armed,
            Err(error) => {
                tracing::warn!(%error, "could not read the workflow repository watches");
                return;
            }
        };
        for (workflow, event) in armed {
            let wanted = enabled
                && lock(&self.inner.defs)
                    .get(&workflow)
                    .is_some_and(|entry| match &entry.result {
                        Err(_) => true,
                        Ok(definition) => definition
                            .trigger
                            .events
                            .as_ref()
                            .is_some_and(|trigger| trigger.kinds.contains(&event)),
                    });
            if !wanted && let Err(error) = self.inner.store.disarm_event(&workflow, event).await {
                tracing::warn!(%error, %workflow, "could not end a workflow's repository watch");
            }
        }
    }

    async fn check_target(
        &self,
        services: &Services,
        target: &Target,
        pages: &mut Pages,
        status: &mut Status,
    ) -> Looked<()> {
        let source = &services.source;
        let store = &self.inner.store;
        let (workflow, event) = (target.workflow.as_str(), target.event);
        let began = self.now();
        let watched = source
            .repository(&target.trigger.project, target.trigger.account.as_deref())
            .await?;
        status.repo = Some(watched.repo.full_name());

        let state = store
            .event_state(workflow, event)
            .await?
            .filter(|state| state.source == watched.key());
        let Some(state) = state else {
            // The first look: what is there now is not new.
            let listed = Self::page(source, &watched, event, 1, pages).await?;
            let floor = listed.items.iter().map(|item| item.number).max();
            store
                .arm_event(workflow, event, &watched.key(), floor.unwrap_or(0), began)
                .await?;
            return Ok(());
        };

        let seen = store.seen_event_items(workflow, event).await?;
        let overlap = chrono::Duration::minutes(OVERLAP_MINUTES);
        let since = state.checked_at - overlap;
        let mut new = BTreeSet::new();
        for page in 1..=MAX_PAGES {
            let listed = Self::page(source, &watched, event, page, pages).await?;
            new.extend(
                listed
                    .items
                    .iter()
                    .map(|item| item.number)
                    .filter(|number| *number > state.floor && !seen.contains(number)),
            );
            // Lists are newest first, by change or by opening. Past an item
            // unchanged since the last look, nothing is newer than that look.
            let reached = listed
                .items
                .iter()
                .any(|item| item.updated_at.is_some_and(|at| at < since));
            if reached || !listed.has_more {
                break;
            }
            if page == MAX_PAGES {
                tracing::warn!(%workflow, event = event.as_str(), "a repository changed more than one look reads; an item opened meanwhile may be missed");
            }
        }

        // The first look reads one page, so an older item can still turn up
        // when someone touches it. The time it was opened decides.
        let earliest =
            (state.armed_at - overlap).max(self.now() - chrono::Duration::hours(CATCH_UP_HOURS));
        let mut complete = true;
        let mut unread = None;
        for (index, number) in new.into_iter().enumerate() {
            if index >= MAX_READS {
                complete = false;
                break;
            }
            let item = match source.read(&watched, event, number).await {
                Ok(item) => item,
                Err(error) if error.gone => {
                    store.mark_event_item(workflow, event, number).await?;
                    continue;
                }
                // One unreadable item does not hold back the newer ones.
                Err(error) if error.retry_at.is_none() => {
                    unread.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if item.created_at.is_some_and(|at| at >= earliest) {
                match self.start_for_item(target, &watched, &item).await? {
                    Begun::Started => {}
                    Begun::Full => {
                        complete = false;
                        break;
                    }
                    Begun::Changed => return Ok(()),
                }
            }
            store.mark_event_item(workflow, event, number).await?;
        }
        // Items left over are found again because the next look reaches as
        // far back as this one did.
        if let Some(error) = unread {
            return Err(error);
        }
        if complete {
            store.event_checked(workflow, event, began).await?;
        }
        Ok(())
    }

    /// One list page, read once per round.
    async fn page(
        source: &Arc<dyn EventSource>,
        watched: &WatchedRepo,
        event: WorkflowEventKind,
        page: u32,
        pages: &mut Pages,
    ) -> Looked<ListedPage> {
        let key = (watched.clone(), event, page);
        if let Some(known) = pages.get(&key) {
            return Ok(known.clone());
        }
        let listed = source.list(watched, event, page).await?;
        pages.insert(key, listed.clone());
        Ok(listed)
    }

    /// Starts the run of one new item, unless it already has one.
    async fn start_for_item(
        &self,
        target: &Target,
        watched: &WatchedRepo,
        item: &OpenedItem,
    ) -> Looked<Begun> {
        // The file may have changed while the forge answered.
        let Some((definition, source)) = self.definition(&target.workflow) else {
            return Ok(Begun::Changed);
        };
        if definition.trigger.events.as_ref() != Some(&target.trigger) {
            return Ok(Begun::Changed);
        }
        let key = format!(
            "rein:{}:{}#{}",
            target.event.as_str(),
            watched.key(),
            item.number
        );
        let known = self.inner.store.run_by_key(&target.workflow, &key).await?;
        if known.is_some() {
            return Ok(Begun::Started);
        }
        let mut payload = Self::defaults(&definition);
        payload.insert("event".into(), event_payload(watched, target.event, item));
        let subject = match definition.subject {
            Some(_) => None,
            None => {
                definition::tidy_subject(&format!("{}#{}", watched.repo.full_name(), item.number))
            }
        };
        let trigger = match target.event {
            WorkflowEventKind::IssueOpened => WorkflowTrigger::Issue,
            WorkflowEventKind::PullRequestOpened => WorkflowTrigger::PullRequest,
        };
        let started = self
            .create_run(
                &definition,
                source,
                Value::Object(payload),
                StartOptions {
                    untrusted: true,
                    subject,
                    key: Some(key),
                    ..StartOptions::new(trigger)
                },
            )
            .await;
        match started {
            Ok(_) => Ok(Begun::Started),
            Err(WorkflowError::Conflict(_)) => Ok(Begun::Full),
            Err(WorkflowError::Off | WorkflowError::NotFound(_)) => Ok(Begun::Changed),
            Err(error) => Err(EventError {
                message: error.to_string(),
                ..EventError::default()
            }),
        }
    }

    /// Links the issue that started a run, or the run above it, to the thread
    /// an agent step just started. A link that cannot be saved is logged and
    /// never fails the step.
    pub(super) async fn attach_triggering_issue(&self, run: &RunRow, thread_id: &ThreadId) {
        let Some(services) = self.inner.forge_events.services.get() else {
            return;
        };
        let Some(issue) = self.triggering_issue(run).await else {
            return;
        };
        let attached = services
            .issues
            .attach(
                thread_id,
                &issue.account_id,
                &issue.repository,
                issue.number,
            )
            .await;
        if let Err(error) = attached {
            tracing::warn!(%error, run = %run.run_id, %thread_id, "could not link a workflow's issue to its thread");
        }
    }

    /// Only a run the daemon started for an issue has one: a webhook or a
    /// form that sends its own `event` does not count.
    async fn triggering_issue(&self, run: &RunRow) -> Option<TriggerIssue> {
        let mut run = run.clone();
        for _ in 0..=MAX_NESTING {
            if run.trigger == WorkflowTrigger::Issue {
                let payload: Value = serde_json::from_str(&run.payload).ok()?;
                return serde_json::from_value(payload.get("event")?.clone()).ok();
            }
            let parent = run.parent?;
            run = self.inner.store.run(&parent.run_id).await.ok()??;
        }
        None
    }
}
