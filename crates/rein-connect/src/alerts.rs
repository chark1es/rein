//! Alert selection and delivery for both phone platforms (ADR-051, ADR-052).
//!
//! Selection is platform-neutral: the same record, dedupe, cutoff and grouping
//! rules decide what to send. Delivery reads each registration's platform and
//! hands an Android row to FCM and an iOS row to APNs, each with its own
//! message shape.
//! Connect may see the same transition many times (a reconnect, a retry, a
//! daemon restart), so the delivered baseline is stored per `(user, thread)`
//! and keyed by the transition id: a replayed frame is dropped before it can
//! queue, while a later transition that repeats the same state still alerts.
//! Transitions that arrive together are grouped: several agents asking for a
//! person become one "N agents need attention" alert, and several finishing
//! become one "N agents finished" alert. A grouped alert names no single
//! thread, so a phone cannot mistake it for the thread already on screen and
//! mute the other agents in the group.
//!
//! The selection functions are pure so the dedupe, cutoff and grouping rules
//! are tested without a database or a network.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::{FutureExt as _, StreamExt as _};
use rein_protocol::{AgentActivity, AgentAlertState};
use sha2::{Digest as _, Sha256};
use tokio::sync::{Mutex, Notify, oneshot};
use uuid::Uuid;

use crate::apns::{ApnsClient, ApnsHeaders};
use crate::crypto::Envelope;
use crate::push::{CLEAR_ALERT, FcmClient, PushMessage, PushPlatform, SendError, is_clear};
use crate::store::{NewPushAlert, NewPushRow, PushAlertMember, PushDeviceRow, PushRetryRow, Store};

/// How many phones one delivery sends to at once (ADR-219).
const MAX_CONCURRENT_SENDS: usize = 10;

/// The most one attempt at one phone may take, token exchange included.
///
/// Each provider request has its own shorter deadline; this bounds the whole
/// attempt, so a phone whose route hangs holds up nothing past it.
pub const DEVICE_DEADLINE: Duration = Duration::from_secs(30);

/// How many attempts one alert gets, the first included.
const MAX_ATTEMPTS: i32 = 8;

/// How many refusals of a token, spread over at least [`DEAD_TOKEN_SPAN`],
/// mark its registration dead (ADR-219).
const DEAD_TOKEN_STRIKES: i32 = 3;

/// The least time a token's refusals must span before it is marked dead, so
/// a relay briefly pointed at the wrong APNs host cannot silence every phone.
const DEAD_TOKEN_SPAN: Duration = Duration::from_secs(24 * 60 * 60);

/// How long past an attempt's deadline a claimed alert stays claimed.
const OUTBOX_LEASE_MARGIN: Duration = Duration::from_secs(30);

/// The longest the outbox loop sleeps without looking.
const OUTBOX_POLL: Duration = Duration::from_secs(30);

/// The first wait before a store call an alert depends on is tried again.
const STORE_RETRY_FIRST: Duration = Duration::from_millis(250);

/// The longest wait between tries of a store call an alert depends on.
const STORE_RETRY_MAX: Duration = Duration::from_secs(5);

/// Backoff for a store call whose failure would lose an alert (ADR-219,
/// amended 2026-12-21): the daemon already counted the alert as handed over
/// and dropped its copy, so the relay keeps trying until the alert would no
/// longer be sent anyway.
struct StoreRetry {
    wait: Duration,
    until: DateTime<Utc>,
}

impl StoreRetry {
    fn until(until: DateTime<Utc>) -> Self {
        Self {
            wait: STORE_RETRY_FIRST,
            until,
        }
    }

    /// Waits before the next try. Returns false, without waiting, once that
    /// try would come too late.
    async fn pause(&mut self) -> bool {
        let wait = chrono::Duration::from_std(self.wait).unwrap_or(chrono::Duration::seconds(5));
        if Utc::now() + wait >= self.until {
            return false;
        }
        tokio::time::sleep(self.wait).await;
        self.wait = (self.wait * 2).min(STORE_RETRY_MAX);
        true
    }
}

/// What an alert is about, for the outbox (ADR-219).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertKind {
    /// Approval, input or a limit: the agent waits for the person.
    Attention,
    /// Completed or failed.
    Finished,
    /// An Android Live Update for a running turn.
    Working,
    /// A new sign-in to the account.
    Device,
}

impl AlertKind {
    fn of(state: AgentAlertState) -> Self {
        if state == AgentAlertState::Working {
            Self::Working
        } else if state.needs_attention() {
            Self::Attention
        } else {
            Self::Finished
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Attention => "attention",
            Self::Finished => "finished",
            Self::Working => "working",
            Self::Device => "device",
        }
    }

    /// How long the relay keeps trying. A person still waited on stays worth
    /// telling for longer than a finish, which providers themselves only hold
    /// five minutes; a running turn's frame is soon out of date.
    fn lifetime(self) -> chrono::Duration {
        match self {
            Self::Attention | Self::Device => chrono::Duration::minutes(10),
            Self::Finished => chrono::Duration::minutes(5),
            Self::Working => chrono::Duration::minutes(2),
        }
    }
}

/// One alert ready to send to each phone.
struct Outgoing {
    data: BTreeMap<String, String>,
    kind: AlertKind,
    /// The thread it is for (its APNs collapse id), or empty for a group or a
    /// sign-in.
    thread_key: String,
    /// The transitions it announces, so a newer state of any of their
    /// threads can replace it while it waits (ADR-219). Empty for a sign-in.
    members: Vec<PushAlertMember>,
    /// When the relay stops trying to send it.
    expires_at: DateTime<Utc>,
    /// What a phone that muted finished turns gets instead.
    when_muted: WhenMuted,
}

/// What a phone that muted finished turns gets in place of one alert
/// (ADR-269).
enum WhenMuted {
    /// The alert itself: no turn in it completed.
    Same,
    /// The alert for its failures, if it has any, and for each turn that
    /// completed a clear, which only a phone that handles it is sent.
    Instead(Vec<Outgoing>),
}

impl WhenMuted {
    /// For an alert built from `members`.
    fn of(members: &[MachineActivity], now: DateTime<Utc>, max_age: Duration) -> Self {
        let (completed, kept): (Vec<MachineActivity>, Vec<MachineActivity>) = members
            .iter()
            .cloned()
            .partition(|member| member.state == AgentAlertState::Completed);
        if completed.is_empty() {
            return Self::Same;
        }
        let mut copies: Vec<Outgoing> = grouped_alerts(&kept)
            .iter()
            .map(|(alert, members)| Outgoing::new(alert, members, now, max_age))
            .collect();
        copies.extend(
            completed
                .iter()
                .map(|member| Outgoing::clear(member, now, max_age)),
        );
        Self::Instead(copies)
    }
}

impl Outgoing {
    /// The alert for `members`, the transitions it was built from.
    fn new(
        alert: &PushAlert,
        members: &[MachineActivity],
        now: DateTime<Utc>,
        max_age: Duration,
    ) -> Self {
        let kind = AlertKind::of(alert.state);
        Self {
            data: alert.data(),
            kind,
            thread_key: if alert.thread_id.is_empty() {
                String::new()
            } else {
                thread_key(&alert.machine_id, &alert.thread_id)
            },
            members: members.iter().map(MachineActivity::member).collect(),
            expires_at: alert_expiry(kind, members, now, max_age),
            when_muted: WhenMuted::of(members, now, max_age),
        }
    }

    /// The quiet frame that takes a completed turn's thread off a phone that
    /// muted its finish (ADR-269).
    ///
    /// It stands in for the finish in the outbox: the same kind, transition
    /// and expiry, so it goes before the next turn's start and only a later
    /// finish replaces it.
    fn clear(member: &MachineActivity, now: DateTime<Utc>, max_age: Duration) -> Self {
        let machine_id = member.machine_name();
        Self {
            data: clear_data(
                member.thread_id.as_str(),
                &machine_id,
                &order_stamp(member.at),
            ),
            kind: AlertKind::Finished,
            thread_key: thread_key(&machine_id, member.thread_id.as_str()),
            members: vec![member.member()],
            expires_at: alert_expiry(
                AlertKind::Finished,
                std::slice::from_ref(member),
                now,
                max_age,
            ),
            when_muted: WhenMuted::Same,
        }
    }

    /// What `device` is sent for this alert: the alert itself or, when that
    /// phone muted finished turns, what is left of it (ADR-269).
    fn copies_for(&self, device: &PushDeviceRow) -> Vec<&Outgoing> {
        match &self.when_muted {
            WhenMuted::Instead(copies) if !device.finished => copies
                .iter()
                .filter(|copy| !is_clear(&copy.data) || device_clears_alerts(device))
                .collect(),
            _ => vec![self],
        }
    }
}

/// When the relay stops trying to send an alert of `kind` (ADR-219).
///
/// Each kind gets its retry lifetime from now. A finish is also bound by the
/// completion cutoff (`REIN_CONNECT_PUSH_COMPLETION_MAX_AGE_SECS`) counted
/// from when it happened, not from the first attempt, so a finish refused
/// for a while is never sent later than the cutoff a fresh one would get. A
/// grouped finish counts from its newest member.
fn alert_expiry(
    kind: AlertKind,
    members: &[MachineActivity],
    now: DateTime<Utc>,
    max_age: Duration,
) -> DateTime<Utc> {
    let retry = now + kind.lifetime();
    if kind != AlertKind::Finished {
        return retry;
    }
    match members.iter().map(|member| member.at).max() {
        Some(newest) => retry
            .min(newest + chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::zero())),
        None => retry,
    }
}

/// When a transition happened, as an Android phone compares it with the
/// thread's others (ADR-269): microseconds, by the clock of the thread's
/// computer.
fn order_stamp(at: DateTime<Utc>) -> String {
    at.timestamp_micros().to_string()
}

/// The frame that removes one thread's notification (ADR-269).
///
/// It names the thread, its computer and when the finish happened (`at`, an
/// [`order_stamp`]), so the phone leaves a newer state of the thread alone.
/// No title, project or words.
fn clear_data(thread_id: &str, machine_id: &str, at: &str) -> BTreeMap<String, String> {
    let mut data = BTreeMap::from([
        (
            rein_protocol::legacy::ALERT_FIELD.to_string(),
            CLEAR_ALERT.to_string(),
        ),
        ("thread_id".to_string(), thread_id.to_string()),
        ("at".to_string(), at.to_string()),
    ]);
    if !machine_id.is_empty() {
        data.insert("machine_id".to_string(), machine_id.to_string());
    }
    data
}

/// A short stable name for one thread on one computer (ADR-219).
///
/// It is the APNs collapse id of the thread's alerts and the outbox's thread
/// key: ASCII, 33 bytes (APNs allows 64), and it names neither id outright.
pub fn thread_key(machine_id: &str, thread_id: &str) -> String {
    let digest = Sha256::digest(format!("{machine_id}\n{thread_id}").as_bytes());
    let mut key = String::with_capacity(33);
    key.push('t');
    for byte in &digest[..16] {
        key.push_str(&format!("{byte:02x}"));
    }
    key
}

/// The most title text one notification line carries.
const MAX_LINE_CHARS: usize = 120;

/// The most bytes a grouped alert's `thread_titles` field may add.
///
/// FCM and APNs both refuse a message over 4096 bytes, and the English `body`
/// already lists the same titles. A group too large for both drops this field,
/// and the phone shows Connect's English body instead of losing the whole
/// alert. The APNs payload also checks its encoded size, because JSON can
/// write a title's byte as up to six (`PushMessage::apns_payload`).
const MAX_GROUP_TITLES_BYTES: usize = 1024;

/// One transition and the computer whose daemon sent it.
///
/// Thread ids are unique per daemon, not across an account's computers, so a
/// tapped alert must name the computer too or the phone asks whichever one is
/// in front for a thread it does not have (ADR-221). Connect fills
/// `machine_id` from the sending daemon's authenticated link, never from the
/// frame, so a daemon cannot point an alert at another computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineActivity {
    /// The transition as the daemon published it.
    pub activity: AgentActivity,
    /// The Connect machine the daemon belongs to, when its device has one.
    pub machine_id: Option<Uuid>,
}

impl MachineActivity {
    /// A transition from the daemon of `machine_id`.
    pub fn new(activity: AgentActivity, machine_id: Option<Uuid>) -> Self {
        Self {
            activity,
            machine_id,
        }
    }

    /// The computer as alert data names it, or empty.
    fn machine_name(&self) -> String {
        self.machine_id
            .map(|machine| machine.to_string())
            .unwrap_or_default()
    }

    /// This transition as an outbox row names it.
    fn member(&self) -> PushAlertMember {
        PushAlertMember {
            thread_id: self.thread_id.to_string(),
            transition: self.transition_id(),
            machine_id: self.machine_id,
        }
    }

    /// Whether `other` is a transition of the same thread on the same computer.
    fn same_thread(&self, other: &Self) -> bool {
        self.activity.thread_id == other.activity.thread_id && self.machine_id == other.machine_id
    }

    /// Whether `newer`, a later transition, makes this one not worth sending
    /// (ADR-219).
    ///
    /// Anything later on the same thread answers a request for the person: an
    /// approval answered on the desktop is followed by `working`, a finish or
    /// another request. A finish is replaced only by a later finish; it is not
    /// dropped for the next turn's start, which must follow it (ADR-053). The
    /// outbox applies the same rules to alerts already written
    /// (`PUSH_OUTBOX_LIVE` in the store).
    fn superseded_by(&self, newer: &Self) -> bool {
        self.same_thread(newer)
            && (self.state.needs_attention()
                || (self.state.is_terminal() && newer.state.is_terminal()))
    }
}

impl std::ops::Deref for MachineActivity {
    type Target = AgentActivity;

    fn deref(&self) -> &AgentActivity {
        &self.activity
    }
}

impl std::ops::DerefMut for MachineActivity {
    fn deref_mut(&mut self) -> &mut AgentActivity {
        &mut self.activity
    }
}

/// One notification Connect decided to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushAlert {
    /// Notification title.
    pub title: String,
    /// Notification body.
    pub body: String,
    /// State that drove it; a grouped finish keeps `failed` when any failed.
    pub state: AgentAlertState,
    /// Thread the tap opens; empty for a grouped alert.
    ///
    /// A group can name several threads, so it names none: the tap opens rein
    /// instead of one thread, and the phone never treats the group as an alert
    /// for whichever thread happens to be on screen.
    pub thread_id: String,
    /// The Connect machine whose thread the tap opens; empty for a grouped
    /// alert or a daemon with no machine (ADR-221).
    pub machine_id: String,
    /// Project name from the record, or empty for a grouped alert.
    ///
    /// Android composes a Live Update's text itself, so it needs the project
    /// on its own rather than folded into the alert body (ADR-053).
    pub project: String,
    /// Number of threads represented.
    pub count: usize,
    /// The thread's own title, cleaned, or empty when it has none.
    ///
    /// `title` and `body` are English for app versions that show them as
    /// sent; a phone that words alerts itself uses this, the state, the
    /// project and the count instead, and says "A thread" in its own
    /// language when this is empty. Empty for a grouped alert.
    pub thread_title: String,
    /// Each grouped thread's title, cleaned, in the body's order; an untitled
    /// thread is an empty entry. Empty for a single alert.
    pub thread_titles: Vec<String>,
    /// When the thread's transition happened; `None` for a grouped alert.
    ///
    /// An Android phone keeps it with the notification, so a clear that
    /// arrives late leaves a newer state alone (ADR-269).
    pub at: Option<DateTime<Utc>>,
}

impl PushAlert {
    /// The string-only data payload FCM carries.
    ///
    /// `title` and `body` are the English wording, kept for app versions that
    /// show them as sent. The other fields let a newer phone word the alert in
    /// its own language: no field here carries a prompt, reply, tool output,
    /// path or credential (ADR-051, ADR-054).
    pub fn data(&self) -> BTreeMap<String, String> {
        let mut data = BTreeMap::from([
            (
                rein_protocol::legacy::ALERT_FIELD.to_string(),
                "agent".to_string(),
            ),
            // A 1.x phone only recognises the pre-rename marker (ADR-066).
            (
                rein_protocol::legacy::LEGACY_ALERT_FIELD.to_string(),
                "agent".to_string(),
            ),
            ("state".to_string(), self.state.as_str().to_string()),
            ("thread_id".to_string(), self.thread_id.clone()),
            ("title".to_string(), self.title.clone()),
            ("body".to_string(), self.body.clone()),
            ("project".to_string(), self.project.clone()),
            ("count".to_string(), self.count.to_string()),
            ("thread_title".to_string(), self.thread_title.clone()),
        ]);
        // The computer the thread lives on, so the tap opens it there and not
        // on whichever computer is in front (ADR-221). An older phone ignores
        // the key; a grouped alert names no thread, so no computer either.
        if !self.machine_id.is_empty() {
            data.insert("machine_id".to_string(), self.machine_id.clone());
        }
        if let Some(at) = self.at {
            data.insert("at".to_string(), order_stamp(at));
        }
        if self.count > 1 {
            // A cleaned title has no line breaks, so one per line is
            // unambiguous, and an empty line is an untitled thread.
            let titles = self.thread_titles.join("\n");
            if titles.len() <= MAX_GROUP_TITLES_BYTES {
                data.insert("thread_titles".to_string(), titles);
            }
        }
        data
    }
}

/// A device name as an alert may carry it: no control characters, at most
/// 64 characters.
fn alert_device_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "A new device".to_string()
    } else {
        clean.to_string()
    }
}

/// The push payload for a new sign-in (ADR-121).
pub fn new_sign_in_data(sign_in: &crate::store::NewSignIn) -> BTreeMap<String, String> {
    let name = alert_device_name(&sign_in.name);
    let (title, body) = match &sign_in.approval_code {
        Some(code) => (
            "A new device is waiting for approval".to_string(),
            format!(
                "{name} wants to join your rein account. Code {code}. Approve or remove it in rein."
            ),
        ),
        None => (
            "New sign-in to your rein account".to_string(),
            format!(
                "{name} signed in. If it wasn't you, remove it in rein under Settings → Devices."
            ),
        ),
    };
    let mut data = BTreeMap::from([
        (
            rein_protocol::legacy::ALERT_FIELD.to_string(),
            "device".to_string(),
        ),
        (
            rein_protocol::legacy::LEGACY_ALERT_FIELD.to_string(),
            "device".to_string(),
        ),
        ("state".to_string(), "new_device".to_string()),
        ("title".to_string(), title),
        ("body".to_string(), body),
        ("count".to_string(), "1".to_string()),
        ("device_id".to_string(), sign_in.device_id.to_string()),
        ("device_name".to_string(), name),
        ("device_kind".to_string(), sign_in.kind.clone()),
    ]);
    if let Some(code) = &sign_in.approval_code {
        data.insert("approval_code".to_string(), code.clone());
    }
    data
}

/// Whether a completion is too old to alert.
///
/// Only finishing states have a cutoff. An approval that sat on the relay is
/// still waiting, so it stays alertable.
pub fn completion_is_stale(
    activity: &AgentActivity,
    now: DateTime<Utc>,
    max_age: Duration,
) -> bool {
    if !activity.state.is_terminal() {
        return false;
    }
    let age = now.signed_duration_since(activity.at);
    age > chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::zero())
}

fn clean(value: &str, fallback: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    trimmed.chars().take(MAX_LINE_CHARS).collect()
}

fn single(activity: &MachineActivity, project: &str) -> PushAlert {
    let title = clean(&activity.thread_title, "A thread");
    let body = match activity.state {
        // Only Android shows this state, as the ongoing Live Update's first
        // frame; the words are what the phone displays while the turn runs.
        AgentAlertState::Working => {
            if project.is_empty() {
                "Working".to_string()
            } else {
                format!("{project} · Working")
            }
        }
        AgentAlertState::Completed => {
            if project.is_empty() {
                "Finished".to_string()
            } else {
                format!("{project} · Finished")
            }
        }
        AgentAlertState::Failed => {
            if project.is_empty() {
                "Failed".to_string()
            } else {
                format!("{project} · Failed")
            }
        }
        AgentAlertState::Approval => "Needs approval".to_string(),
        AgentAlertState::Input => "Asks for input".to_string(),
        AgentAlertState::Limit => "Stopped at a limit".to_string(),
    };
    PushAlert {
        title,
        body,
        state: activity.state,
        thread_id: activity.thread_id.to_string(),
        machine_id: activity.machine_name(),
        project: project.to_string(),
        count: 1,
        thread_title: clean(&activity.thread_title, ""),
        thread_titles: Vec::new(),
        at: Some(activity.at),
    }
}

fn grouped(activities: &[MachineActivity]) -> PushAlert {
    let needs_attention = activities
        .iter()
        .all(|activity| activity.state.needs_attention());
    let mut titles: Vec<String> = Vec::new();
    let mut thread_titles: Vec<String> = Vec::new();
    for activity in activities {
        let title = clean(&activity.thread_title, "A thread");
        if !titles.contains(&title) {
            titles.push(title);
        }
        let raw = clean(&activity.thread_title, "");
        if !thread_titles.contains(&raw) {
            thread_titles.push(raw);
        }
    }
    let count = activities.len();
    let title = if needs_attention {
        format!(
            "{count} agent{} need{} attention",
            if count == 1 { "" } else { "s" },
            if count == 1 { "s" } else { "" },
        )
    } else {
        format!(
            "{count} agent{} finished",
            if count == 1 { "" } else { "s" }
        )
    };
    let state = if needs_attention {
        // Input is the stronger hand: it asks for an answer, not only a yes/no.
        // A limit needs the person too; it ranks below the two direct asks.
        if activities
            .iter()
            .any(|activity| activity.state == AgentAlertState::Input)
        {
            AgentAlertState::Input
        } else if activities
            .iter()
            .any(|activity| activity.state == AgentAlertState::Approval)
        {
            AgentAlertState::Approval
        } else {
            AgentAlertState::Limit
        }
    } else if activities
        .iter()
        .any(|activity| activity.state == AgentAlertState::Failed)
    {
        AgentAlertState::Failed
    } else {
        AgentAlertState::Completed
    };
    PushAlert {
        title,
        body: titles.join(" · "),
        state,
        // Naming the first thread would let a phone that has that thread open
        // drop the whole group, losing the other threads' alerts.
        thread_id: String::new(),
        machine_id: String::new(),
        project: String::new(),
        count,
        thread_title: String::new(),
        thread_titles,
        at: None,
    }
}

/// The latest transition per thread, in first-seen order.
///
/// A thread that asks twice inside one group window is still one agent the
/// person has to answer, so the later transition replaces the earlier one.
fn latest_per_thread(activities: &[MachineActivity]) -> Vec<MachineActivity> {
    let mut ordered: Vec<MachineActivity> = Vec::new();
    for activity in activities {
        match ordered
            .iter_mut()
            .find(|existing| existing.same_thread(activity))
        {
            Some(existing) => *existing = activity.clone(),
            None => ordered.push(activity.clone()),
        }
    }
    ordered
}

/// Turns a batch of new transitions into the alerts it deserves.
///
/// Attention and completion form separate groups, so two agents asking for a
/// person produce one attention alert even if a third finished in the same
/// window. A group of one keeps that thread's own title and link, and a thread
/// that raised several transitions contributes only its latest one.
pub fn group_activities(activities: &[MachineActivity]) -> Vec<PushAlert> {
    grouped_alerts(activities)
        .into_iter()
        .map(|(alert, _)| alert)
        .collect()
}

/// [`group_activities`], each alert with the transitions it was built from.
fn grouped_alerts(activities: &[MachineActivity]) -> Vec<(PushAlert, Vec<MachineActivity>)> {
    // `working` is an ongoing update per thread, never part of an alert group:
    // counting a turn that just started as "finished" would be wrong.
    let activities: Vec<MachineActivity> = latest_per_thread(activities)
        .into_iter()
        .filter(|activity| activity.state != AgentAlertState::Working)
        .collect();
    let mut attention: Vec<MachineActivity> = Vec::new();
    let mut finished: Vec<MachineActivity> = Vec::new();
    for activity in &activities {
        if activity.state.needs_attention() {
            attention.push(activity.clone());
        } else {
            finished.push(activity.clone());
        }
    }
    let mut alerts = Vec::new();
    if attention.len() == 1 {
        alerts.push((single(&attention[0], &attention[0].project_name), attention));
    } else if attention.len() > 1 {
        alerts.push((grouped(&attention), attention));
    }
    if finished.len() == 1 {
        alerts.push((single(&finished[0], &finished[0].project_name), finished));
    } else if finished.len() > 1 {
        alerts.push((grouped(&finished), finished));
    }
    alerts
}

/// The most threads one collecting group holds. Past it the oldest is
/// dropped: an alert for hundreds of threads says "N agents finished" either
/// way.
const MAX_GROUP_THREADS: usize = 256;

/// The most delivery jobs one account's queue holds while its worker waits
/// on a slow push provider. Past it the oldest two adjacent group flushes are
/// merged into one, and failing that the oldest job is dropped (ADR-127).
const MAX_QUEUED_JOBS: usize = 64;

#[derive(Default)]
struct PendingGroup {
    activities: Vec<MachineActivity>,
    /// The window this group's timer was started for, once it has one.
    ///
    /// A turn start can take the group away before its timer fires, and the
    /// account's next group gets a fresh window. The old timer still wakes up,
    /// so it carries this number and only flushes a group that still has it:
    /// otherwise it would send the next group early and split one burst into
    /// two alerts.
    window: Option<u64>,
}

impl PendingGroup {
    /// Records one transition and returns the window to start a timer for.
    ///
    /// Only the first transition of a window starts the timer; later ones are
    /// carried by the flush it already owns. A service built for a caller that
    /// flushes itself never starts one. `next_window` is only called when a
    /// timer is started.
    fn push(
        &mut self,
        activity: MachineActivity,
        auto_flush: bool,
        next_window: impl FnOnce() -> u64,
    ) -> Option<u64> {
        // A thread contributes only its latest transition to a group (see
        // `latest_per_thread`), so a repeat replaces it in place and the
        // group is bounded by its threads, then by `MAX_GROUP_THREADS`
        // (ADR-127).
        if let Some(existing) = self
            .activities
            .iter_mut()
            .find(|queued| queued.same_thread(&activity))
        {
            *existing = activity;
        } else {
            if self.activities.len() >= MAX_GROUP_THREADS {
                self.activities.remove(0);
            }
            self.activities.push(activity);
        }
        if !auto_flush || self.window.is_some() {
            return None;
        }
        let window = next_window();
        self.window = Some(window);
        Some(window)
    }
}

/// Takes the account's collecting group if it still belongs to this window.
///
/// A timer whose group a turn start already took finds either nothing or the
/// account's next group, which has its own timer; it leaves that one alone.
fn take_window(
    pending: &mut HashMap<Uuid, PendingGroup>,
    user_id: Uuid,
    window: u64,
) -> Option<Vec<MachineActivity>> {
    if pending.get(&user_id)?.window != Some(window) {
        return None;
    }
    pending.remove(&user_id).map(|group| group.activities)
}

/// Takes the account's collecting group when it holds this thread.
///
/// The whole group goes out early rather than only the thread's entry, so an
/// iPhone still gets the finish (it has no Live Update to protect) and the
/// other threads in the group are not split into a second alert. The
/// thread's own request for the person, if the group holds one, is dropped:
/// the turn starting again means it was answered.
fn take_group_with(
    pending: &mut HashMap<Uuid, PendingGroup>,
    user_id: Uuid,
    activity: &MachineActivity,
) -> Option<Vec<MachineActivity>> {
    let holds_thread = pending.get(&user_id).is_some_and(|group| {
        group
            .activities
            .iter()
            .any(|queued| queued.same_thread(activity))
    });
    if !holds_thread {
        return None;
    }
    // The turn started again, so a request for the person in the same group
    // was answered: only its finish, if any, still goes out (ADR-219).
    let mut activities = pending.remove(&user_id)?.activities;
    activities.retain(|queued| !queued.superseded_by(activity));
    (!activities.is_empty()).then_some(activities)
}

/// Drops queued transitions that `newer` replaces (ADR-219).
///
/// A worker behind a slow provider would otherwise send an approval that was
/// answered while it waited. Each thread's own latest job still goes.
fn supersede_queued(queue: &mut VecDeque<DeliveryJob>, newer: &[&MachineActivity]) {
    let replaced = |queued: &MachineActivity| newer.iter().any(|next| queued.superseded_by(next));
    for job in queue.iter_mut() {
        match job {
            DeliveryJob::Flush { activities, .. } => activities.retain(|queued| !replaced(queued)),
            DeliveryJob::Working { before, .. } => {
                if let Some(group) = before {
                    group.retain(|queued| !replaced(queued));
                    if group.is_empty() {
                        *before = None;
                    }
                }
            }
            #[cfg(test)]
            DeliveryJob::Panic => {}
        }
    }
}

/// Makes room in a full delivery queue without reordering it.
///
/// Two adjacent group flushes become one (the phone gets one grouped alert
/// instead of two, each thread still with its latest transition). With no
/// such pair, the oldest job goes: under a provider this slow it would arrive
/// stale anyway. Whoever waits on a dropped flush is let go.
fn bound_queue(queue: &mut VecDeque<DeliveryJob>) {
    let pair = queue
        .iter()
        .zip(queue.iter().skip(1))
        .position(|pair| matches!(pair, (DeliveryJob::Flush { .. }, DeliveryJob::Flush { .. })));
    if let Some(index) = pair
        && let Some(DeliveryJob::Flush {
            activities: later,
            done: later_done,
        }) = queue.remove(index + 1)
        && let Some(DeliveryJob::Flush { activities, done }) = queue.get_mut(index)
    {
        activities.extend(later);
        done.extend(later_done);
        return;
    }
    if queue.pop_front().is_some() {
        tracing::warn!("an account's push queue is full; dropped its oldest delivery");
    }
}

/// One account's waiting deliveries.
#[derive(Default)]
struct AccountQueue {
    jobs: VecDeque<DeliveryJob>,
    /// The token of the worker draining it, if any. Cleared by that worker's
    /// guard if its task ends any way but finding the queue empty (it was
    /// aborted), so the next job starts a new worker instead of waiting in a
    /// queue nobody drains.
    worker: Option<u64>,
}

/// Marks an account's queue as having no worker if the worker's task ends
/// without removing it.
///
/// It only ever clears its own worker's token: once a worker has removed its
/// empty queue (disarming the guard under the same lock), a new queue for the
/// account may already have a new worker, whose token must survive.
struct WorkerGuard<'a> {
    workers: &'a StdMutex<HashMap<Uuid, AccountQueue>>,
    user_id: Uuid,
    token: u64,
    armed: bool,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut workers = self
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(queue) = workers.get_mut(&self.user_id)
            && queue.worker == Some(self.token)
        {
            queue.worker = None;
        }
    }
}

/// The platform a stored device row is for (ADR-052).
pub fn device_platform(device: &PushDeviceRow) -> PushPlatform {
    PushPlatform::parse(Some(device.platform.as_str()))
}

/// The first phone app release that shows a `working` frame as a Live Update.
///
/// Older Android builds have no Live Update code and would show "Working" as an
/// ordinary alert on every turn start, so a row registered by one is never sent
/// that state. The comparison is on the numeric release only, so a pre-release
/// of this version counts (ADR-053).
pub const LIVE_UPDATES_MIN_APP_VERSION: (u64, u64, u64) = (1, 0, 2);

/// The numeric `major.minor.patch` of a registered app version, if it has one.
fn release_triple(version: &str) -> Option<(u64, u64, u64)> {
    let core = version
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether this phone may be sent a turn-start (`working`) frame.
///
/// Only an Android app new enough to render it as an ongoing Live Update gets
/// one. A row with no version, or one that cannot be read, is treated as an
/// older build: a missed Live Update is quiet, a stray alert is not.
pub fn device_shows_live_updates(device: &PushDeviceRow) -> bool {
    if device_platform(device) != PushPlatform::Android {
        return false;
    }
    device
        .app_version
        .as_deref()
        .and_then(release_triple)
        .is_some_and(|version| version >= LIVE_UPDATES_MIN_APP_VERSION)
}

/// Whether this phone may be sent the frame that removes a thread's
/// notification (ADR-269).
///
/// Only an Android build that said so when it registered: an older one would
/// show the frame as an alert, and an iPhone's alerts are shown by iOS.
pub fn device_clears_alerts(device: &PushDeviceRow) -> bool {
    device.clears && device_platform(device) == PushPlatform::Android
}

/// Whether this relay has a sender for that platform.
///
/// A relay with only FCM configured must not try to send an iPhone's APNs
/// token to Google, and the reverse: each platform has its own sender.
pub fn platform_has_sender(platform: PushPlatform, fcm: bool, apns: bool) -> bool {
    match platform {
        PushPlatform::Android => fcm,
        PushPlatform::Ios => apns,
    }
}

/// One piece of work for an account's delivery worker.
///
/// Every job carries the transitions it sends, taken from the collecting group
/// when the job was queued. A job never reads `pending` when it runs: a worker
/// can be behind a slow push provider, and by then `pending` may hold
/// transitions Connect saw after jobs still waiting in the queue. Sending one of
/// those early would put a turn's finish ahead of its own turn-start update and
/// leave a stale "Working" entry on the phone (ADR-053).
enum DeliveryJob {
    /// Send a group of transitions.
    ///
    /// `done` is signalled once the group (and every job queued before it) has
    /// been delivered, so a caller can wait for the queue to drain.
    Flush {
        activities: Vec<MachineActivity>,
        done: Vec<oneshot::Sender<()>>,
    },
    /// Send one turn-start update, after the collecting group that held the
    /// same thread when the update arrived.
    Working {
        activity: MachineActivity,
        before: Option<Vec<MachineActivity>>,
    },
    /// A job that panics, so a test can prove the worker outlives it.
    #[cfg(test)]
    Panic,
}

/// The relay-side alert service.
pub struct AlertService {
    store: Store,
    fcm: Arc<FcmClient>,
    apns: Arc<ApnsClient>,
    group_window: Duration,
    max_age: Duration,
    /// Whether `ingest` starts a timer for the group window. Only a test that
    /// calls `flush` itself turns this off.
    auto_flush: bool,
    pending: Mutex<HashMap<Uuid, PendingGroup>>,
    /// The number the next group window's timer gets.
    next_window: AtomicU64,
    /// Each account's delivery worker, while it has work.
    ///
    /// A worker drains its queue in arrival order, so a deferred group and a
    /// turn-start update for the same thread reach the phone in the order
    /// Connect saw them: the finish of a turn sent after the next turn's
    /// `working` frame would replace the ongoing entry while the agent is still
    /// running (ADR-053). Senders only enqueue, so nothing on the relay loop
    /// waits for FCM or APNs. A worker removes its own entry once its queue is
    /// empty, so the map holds only accounts with deliveries in flight. Each
    /// queue is bounded by [`MAX_QUEUED_JOBS`].
    workers: StdMutex<HashMap<Uuid, AccountQueue>>,
    /// The token the next delivery worker gets.
    next_worker: AtomicU64,
    /// Seals alerts kept for another attempt; without it there is no outbox
    /// and a failed attempt is only logged (ADR-219).
    envelope: Option<Envelope>,
    /// Wakes the outbox loop when an alert is queued for another attempt.
    outbox_wake: Notify,
    /// The most one attempt at one phone may take.
    device_deadline: Duration,
    /// This relay process, as the store names the holder of a pending finish
    /// (ADR-219, amended 2026-12-21).
    relay_id: Uuid,
    /// How many transitions reached `ingest`, so a relay test can prove a
    /// gated frame never got this far.
    #[cfg(test)]
    pub(crate) ingested: std::sync::atomic::AtomicUsize,
}

impl AlertService {
    /// Builds the service around the store and the two platform senders.
    pub fn new(
        store: Store,
        fcm: Arc<FcmClient>,
        apns: Arc<ApnsClient>,
        group_window: Duration,
        max_age: Duration,
    ) -> Self {
        Self {
            store,
            fcm,
            apns,
            group_window,
            max_age,
            auto_flush: true,
            pending: Mutex::new(HashMap::new()),
            next_window: AtomicU64::new(0),
            workers: StdMutex::new(HashMap::new()),
            next_worker: AtomicU64::new(1),
            envelope: None,
            outbox_wake: Notify::new(),
            device_deadline: DEVICE_DEADLINE,
            relay_id: Uuid::now_v7(),
            #[cfg(test)]
            ingested: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The same service with a durable outbox (ADR-219).
    ///
    /// An alert a provider did not take for a reason worth another try (a
    /// 429, a 5xx, a connection that never opened) is sealed with `envelope`
    /// and kept in Postgres, then tried again with backoff until it is
    /// delivered, replaced by a newer alert for its thread, or expires.
    /// [`Self::spawn_outbox`] runs the retries.
    pub fn with_outbox(mut self, envelope: Envelope) -> Self {
        self.envelope = Some(envelope);
        self
    }

    /// The same service with another per-phone deadline, so a test need not
    /// wait out the real one.
    #[doc(hidden)]
    pub fn with_device_deadline(mut self, deadline: Duration) -> Self {
        self.device_deadline = deadline;
        self
    }

    /// The same service with the flush left to the caller.
    ///
    /// The relay always lets `ingest` schedule the window. A test that calls
    /// `flush` itself uses this so a slow database write cannot let the window
    /// expire between two transitions that belong to one group.
    #[doc(hidden)]
    pub fn manual_flush(mut self) -> Self {
        self.auto_flush = false;
        self
    }

    /// Records one transition and queues its delivery.
    ///
    /// The relay's read loop awaits this, so it only writes the baseline and
    /// enqueues: FCM and APNs are called from the account's delivery worker,
    /// and a slow push provider never stops Connect reading a machine's socket.
    /// The baseline is written first, so a duplicate published while the group
    /// is still collecting is dropped.
    pub async fn ingest(self: &Arc<Self>, user_id: Uuid, activity: AgentActivity) {
        self.ingest_from(user_id, None, activity).await;
    }

    /// [`Self::ingest`] for a transition from the daemon of `machine_id`.
    ///
    /// The relay passes the machine its authenticated daemon link belongs to,
    /// so a single alert's tap opens the thread on that computer (ADR-221).
    pub async fn ingest_from(
        self: &Arc<Self>,
        user_id: Uuid,
        machine_id: Option<Uuid>,
        activity: AgentActivity,
    ) {
        let activity = MachineActivity::new(activity, machine_id);
        #[cfg(test)]
        self.ingested
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let durable = self.envelope.is_some();
        let stale = completion_is_stale(&activity, Utc::now(), self.max_age);
        // A finish this relay will write is marked pending as it is recorded,
        // so the thread's later alerts wait for it even when they reach
        // another relay first (ADR-219, amended 2026-12-21).
        let hold_finish =
            (durable && !stale && activity.state.is_terminal()).then_some(self.relay_id);
        // Recording the transition is also what replaces an older alert of
        // the thread waiting in the outbox (ADR-219): it happens here, before
        // the account's delivery worker, which may be behind a slow provider.
        match self
            .store
            .claim_push_transition(
                user_id,
                activity.thread_id.as_str(),
                activity.state.as_str(),
                &activity.transition_id(),
                durable,
                hold_finish,
            )
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(%error, "could not record the push baseline");
                return;
            }
        }
        if stale {
            return;
        }
        // With an outbox every alert is written for every phone, whatever
        // senders this relay has: another relay sharing the database sends
        // the platforms this one cannot (ADR-219, amended 2026-12-21).
        if !durable && !self.fcm.configured() && !self.apns.configured() {
            return;
        }
        // A turn that started is an ongoing Live Update for its own thread on
        // Android, not an alert to group with finishing ones (ADR-053). The
        // claimed transition above already makes a replay of this frame a
        // no-op, so each state change updates the phone at most once.
        if activity.state == AgentAlertState::Working {
            // A queued message starts its turn the moment the previous one
            // finishes, so that finish is usually still waiting out the group
            // window. It goes out first, in the same job: delivered later, it
            // would reuse the thread's notification and replace the new turn's
            // Live Update. Only what is collecting now goes with it; a finish
            // that arrives after this frame stays for its own flush. The job is
            // queued under the same lock, so no flush can slip in between.
            let mut pending = self.pending.lock().await;
            let before = take_group_with(&mut pending, user_id, &activity);
            self.enqueue(user_id, DeliveryJob::Working { activity, before });
            return;
        }
        let window = {
            let mut pending = self.pending.lock().await;
            pending
                .entry(user_id)
                .or_default()
                .push(activity, self.auto_flush, || {
                    self.next_window.fetch_add(1, Ordering::Relaxed)
                })
        };
        if let Some(window) = window {
            let service = Arc::clone(self);
            let delay = self.group_window;
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                service.queue_window(user_id, window).await;
            });
        }
    }

    /// Queues the group a window timer was started for, if it is still
    /// collecting.
    ///
    /// The group is taken and queued under the `pending` lock, like every
    /// other flush, so the queue keeps the order Connect saw the transitions.
    async fn queue_window(self: &Arc<Self>, user_id: Uuid, window: u64) {
        let mut pending = self.pending.lock().await;
        if let Some(activities) = take_window(&mut pending, user_id, window) {
            self.enqueue(
                user_id,
                DeliveryJob::Flush {
                    activities,
                    done: Vec::new(),
                },
            );
        }
    }

    /// Takes the collecting group and queues it, under the `pending` lock.
    ///
    /// Queuing under the lock keeps the queue in the order Connect saw the
    /// transitions: a turn-start that takes the group with it is queued under
    /// the same lock. The group's own window timer, if it has one, then finds
    /// nothing to send.
    async fn queue_flush(self: &Arc<Self>, user_id: Uuid, done: oneshot::Sender<()>) {
        let mut pending = self.pending.lock().await;
        let activities = pending
            .remove(&user_id)
            .map(|group| group.activities)
            .unwrap_or_default();
        self.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities,
                done: vec![done],
            },
        );
    }

    /// Sends the collecting group now and waits until the account's queue,
    /// including everything enqueued before this call, has been delivered.
    ///
    /// Public so tests can drain without waiting for the window.
    pub async fn flush(self: &Arc<Self>, user_id: Uuid) {
        let (done, finished) = oneshot::channel();
        self.queue_flush(user_id, done).await;
        let _ = finished.await;
    }

    /// Hands a job to the account's delivery worker, starting one if needed.
    ///
    /// The job is queued under the map lock, and a worker only removes the
    /// queue under the same lock after finding it empty, so a job is never
    /// left in a queue nobody drains: a queue whose worker was aborted is
    /// marked as having none and gets a new one here. A full queue is bounded
    /// first.
    fn enqueue(self: &Arc<Self>, user_id: Uuid, job: DeliveryJob) {
        let mut workers = self
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let queue = workers.entry(user_id).or_default();
        match &job {
            DeliveryJob::Flush { activities, .. } => {
                supersede_queued(&mut queue.jobs, &activities.iter().collect::<Vec<_>>());
            }
            DeliveryJob::Working { activity, before } => {
                let mut newer: Vec<&MachineActivity> = before.iter().flatten().collect();
                newer.push(activity);
                supersede_queued(&mut queue.jobs, &newer);
            }
            #[cfg(test)]
            DeliveryJob::Panic => {}
        }
        if queue.jobs.len() >= MAX_QUEUED_JOBS {
            bound_queue(&mut queue.jobs);
        }
        queue.jobs.push_back(job);
        if queue.worker.is_some() {
            return;
        }
        let token = self.next_worker.fetch_add(1, Ordering::Relaxed);
        queue.worker = Some(token);
        drop(workers);
        let service = Arc::clone(self);
        tokio::spawn(async move { service.run_worker(user_id, token).await });
    }

    /// Drains one account's queue in order, then removes it.
    async fn run_worker(&self, user_id: Uuid, token: u64) {
        let mut guard = WorkerGuard {
            workers: &self.workers,
            user_id,
            token,
            armed: true,
        };
        loop {
            let job = {
                let mut workers = self
                    .workers
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                match workers
                    .get_mut(&user_id)
                    .and_then(|queue| queue.jobs.pop_front())
                {
                    Some(job) => job,
                    None => {
                        // Disarmed under the lock that removes the queue: a
                        // queue made after this is another worker's.
                        guard.armed = false;
                        workers.remove(&user_id);
                        return;
                    }
                }
            };
            // A panic in one delivery must not end the worker: the jobs
            // queued behind it would sit in a queue nobody drains.
            if let Err(panic) = AssertUnwindSafe(self.run_job(user_id, job))
                .catch_unwind()
                .await
            {
                let message = panic
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                tracing::error!(%user_id, panic = %message, "a push delivery panicked");
            }
        }
    }

    /// Jobs waiting in one account's queue, for tests.
    #[cfg(test)]
    fn queued_jobs(&self, user_id: Uuid) -> usize {
        self.workers
            .lock()
            .unwrap()
            .get(&user_id)
            .map_or(0, |queue| queue.jobs.len())
    }

    async fn run_job(&self, user_id: Uuid, job: DeliveryJob) {
        match job {
            DeliveryJob::Flush { activities, done } => {
                if !activities.is_empty() {
                    self.deliver_group(user_id, &activities).await;
                }
                for done in done {
                    let _ = done.send(());
                }
            }
            DeliveryJob::Working { activity, before } => {
                if let Some(activities) = before {
                    self.deliver_group(user_id, &activities).await;
                }
                self.deliver_working(user_id, &activity).await;
            }
            #[cfg(test)]
            DeliveryJob::Panic => panic!("a test delivery panicked"),
        }
    }

    /// Whether the account has a delivery worker, that is, deliveries queued
    /// or in flight. An idle account has no entry.
    pub fn delivery_in_flight(&self, user_id: Uuid) -> bool {
        self.workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains_key(&user_id)
    }

    /// Sends the alerts a batch of transitions deserves to every phone.
    async fn deliver_group(&self, user_id: Uuid, activities: &[MachineActivity]) {
        let alerts = grouped_alerts(activities);
        if alerts.is_empty() {
            return;
        }
        let now = Utc::now();
        let outgoing: Vec<Outgoing> = alerts
            .iter()
            .map(|(alert, members)| Outgoing::new(alert, members, now, self.max_age))
            .collect();
        let until = outgoing
            .iter()
            .map(|alert| alert.expires_at)
            .max()
            .unwrap_or(now);
        let Some(devices) = self.push_devices_until(user_id, until).await else {
            return;
        };
        self.deliver(user_id, &devices, &outgoing).await;
    }

    /// The account's registrations, tried again on a store error until
    /// `until`, the latest an alert waiting on them is still worth sending.
    async fn push_devices_until(
        &self,
        user_id: Uuid,
        until: DateTime<Utc>,
    ) -> Option<Vec<PushDeviceRow>> {
        let mut retry = StoreRetry::until(until);
        loop {
            match self.store.push_devices(user_id).await {
                Ok(devices) => return Some(devices),
                Err(error) => {
                    if !retry.pause().await {
                        tracing::warn!(%error, "could not list push devices; the alert is dropped");
                        return None;
                    }
                    tracing::warn!(%error, "could not list push devices; trying again");
                }
            }
        }
    }

    /// Sends one turn-start update to this account's Android phones.
    ///
    /// iOS has no Live Update equivalent here, so an iPhone is not sent this
    /// record at all: its `working` state would otherwise become a visible
    /// alert for a turn that has not finished. An Android build older than
    /// [`LIVE_UPDATES_MIN_APP_VERSION`] is skipped for the same reason
    /// (ADR-053). The turn running again already replaced any request of the
    /// thread still waiting in the outbox, on every phone, when it was
    /// recorded; a waiting finish stays, and on Android this update is sent
    /// after it (ADR-219).
    async fn deliver_working(&self, user_id: Uuid, activity: &MachineActivity) {
        // With an outbox it is written even by a relay without FCM, for one
        // that has it (ADR-219, amended 2026-12-21).
        if self.envelope.is_none() && !self.fcm.configured() {
            return;
        }
        let alert = single(activity, &activity.project_name);
        let outgoing = Outgoing::new(
            &alert,
            std::slice::from_ref(activity),
            Utc::now(),
            self.max_age,
        );
        let Some(devices) = self.push_devices_until(user_id, outgoing.expires_at).await else {
            return;
        };
        let eligible: Vec<PushDeviceRow> = devices
            .into_iter()
            .filter(device_shows_live_updates)
            .collect();
        self.deliver(user_id, &eligible, &[outgoing]).await;
    }

    /// Tells the account's other phones that a device signed in (ADR-121).
    ///
    /// The English title and body are what every phone shows today; the
    /// other fields let a later phone word it in its own language. Nothing
    /// here is a credential: the device's name, its kind, and, when the
    /// account asks for approval, the code both screens show.
    pub async fn notify_new_sign_in(&self, sign_in: &crate::store::NewSignIn) {
        let alert = Outgoing {
            data: new_sign_in_data(sign_in),
            kind: AlertKind::Device,
            thread_key: String::new(),
            members: Vec::new(),
            expires_at: Utc::now() + AlertKind::Device.lifetime(),
            when_muted: WhenMuted::Same,
        };
        let Some(devices) = self
            .push_devices_until(sign_in.user_id, alert.expires_at)
            .await
        else {
            return;
        };
        let own = sign_in.device_id.to_string();
        let others: Vec<PushDeviceRow> = devices
            .into_iter()
            .filter(|device| device.device_id != own)
            .collect();
        self.deliver(sign_in.user_id, &others, &[alert]).await;
    }

    /// The platforms this relay has a sender for, as registrations name them.
    fn sender_platforms(&self) -> Vec<&'static str> {
        let mut platforms = Vec::new();
        if self.fcm.configured() {
            platforms.push(PushPlatform::Android.as_str());
        }
        if self.apns.configured() {
            platforms.push(PushPlatform::Ios.as_str());
        }
        platforms
    }

    /// Sends `alerts` to every phone in `devices` (ADR-219).
    ///
    /// With an outbox (the relay always has one) each alert is first written
    /// to Postgres, one sealed row per phone, and then sent from there: each
    /// phone gets its alerts one at a time and in order, whether fresh or
    /// tried again, and up to [`MAX_CONCURRENT_SENDS`] phones are sent to at
    /// once, so one whose provider route hangs costs only its own delivery.
    ///
    /// The outbox gets a row for every phone, whatever senders this relay
    /// has: the platform is chosen when a row is claimed, so a relay with only
    /// FCM leaves an iPhone's row for one with APNs instead of marking the
    /// alert delivered with nothing written (ADR-219, amended 2026-12-21).
    async fn deliver(&self, user_id: Uuid, devices: &[PushDeviceRow], alerts: &[Outgoing]) {
        if alerts.is_empty() {
            return;
        }
        let Some(envelope) = &self.envelope else {
            let fcm = self.fcm.configured();
            let apns = self.apns.configured();
            let targets: Vec<&PushDeviceRow> = devices
                .iter()
                .filter(|device| platform_has_sender(device_platform(device), fcm, apns))
                .collect();
            self.deliver_direct(&targets, alerts).await;
            return;
        };
        let targets: Vec<&PushDeviceRow> = devices.iter().collect();
        for alert in alerts {
            self.persist(envelope, user_id, &targets, alert).await;
        }
        self.dispatch(envelope, Some(user_id)).await;
    }

    /// Without an outbox: one attempt per phone, straight from memory.
    async fn deliver_direct(&self, targets: &[&PushDeviceRow], alerts: &[Outgoing]) {
        futures::stream::iter(targets.iter().copied())
            .for_each_concurrent(MAX_CONCURRENT_SENDS, |device| async move {
                for alert in alerts {
                    for copy in alert.copies_for(device) {
                        let result = self
                            .send_once(device, &copy.data, &copy.thread_key, Uuid::now_v7())
                            .await;
                        self.settle(device, result, 1, copy.expires_at).await;
                    }
                }
            })
            .await;
    }

    /// Writes one alert to the outbox for each of `targets` (ADR-219).
    ///
    /// A phone that muted finished turns gets a row for the failures only, and
    /// one that clears the thread's notification for each turn that completed
    /// if its build handles that (ADR-269). They are part of the same write,
    /// so the transitions are never marked delivered with one phone's copy
    /// missing.
    ///
    /// The write also marks the alert's transitions delivered, in one
    /// transaction. If it fails, nothing was sent and the transitions stay
    /// undelivered. The daemon has usually dropped its copy by then (the
    /// relay took the frame), so the write, which is safe to repeat, is tried
    /// again with backoff until the alert expires (ADR-219, amended
    /// 2026-12-21). The account's later deliveries wait behind it, which keeps
    /// their order.
    async fn persist(
        &self,
        envelope: &Envelope,
        user_id: Uuid,
        targets: &[&PushDeviceRow],
        alert: &Outgoing,
    ) {
        let mut rows = Vec::with_capacity(targets.len());
        // An alert already past its expiry (a finish past the cutoff) is not
        // sent, but its transitions are still recorded as handled.
        if alert.expires_at > Utc::now() {
            let copies = targets.iter().flat_map(|device| {
                alert
                    .copies_for(device)
                    .into_iter()
                    .map(move |copy| (device, copy))
            });
            for (device, copy) in copies {
                let plain = match serde_json::to_string(&copy.data) {
                    Ok(plain) => plain,
                    Err(error) => {
                        tracing::warn!(%error, "could not encode a push alert");
                        return;
                    }
                };
                let id = Uuid::now_v7();
                match envelope.seal_str(&plain, &outbox_aad(id, device.id)) {
                    Ok(sealed) => rows.push(NewPushRow {
                        id,
                        push_device_id: device.id,
                        thread_key: copy.thread_key.clone(),
                        members: copy.members.clone(),
                        sealed,
                    }),
                    Err(error) => tracing::warn!(%error, "could not seal a push alert"),
                }
            }
        }
        let mut retry = StoreRetry::until(alert.expires_at);
        loop {
            let queued = self
                .store
                .queue_push_alert(NewPushAlert {
                    user_id,
                    kind: alert.kind.as_str(),
                    members: &alert.members,
                    expires_at: alert.expires_at,
                    rows: rows.clone(),
                    relay: Some(self.relay_id),
                })
                .await;
            let Err(error) = queued else {
                return;
            };
            if !retry.pause().await {
                tracing::warn!(
                    %error,
                    "could not write a push alert to the outbox before it expired; it was not sent"
                );
                return;
            }
            tracing::warn!(%error, "could not write a push alert to the outbox; trying again");
        }
    }

    /// Sends what the outbox has ready, until nothing more is (ADR-219).
    /// Returns how many alerts it took.
    ///
    /// It takes only as many rows as it has free send slots, so a row it
    /// takes is sent at once and never waits out its claim unsent, and it
    /// looks again each time a send ends: that phone's next alert may be
    /// ready now. `scope` limits it to one account.
    ///
    /// A relay with no sender still runs the claim, which deletes expired and
    /// replaced rows: it may be the only relay running, and alerts must not
    /// stay in Postgres past their expiry (PRIVACY.md).
    async fn dispatch(&self, envelope: &Envelope, scope: Option<Uuid>) -> usize {
        let platforms = self.sender_platforms();
        let lease = self.device_deadline + OUTBOX_LEASE_MARGIN;
        let mut sending = futures::stream::FuturesUnordered::new();
        let mut taken = 0;
        loop {
            let free = MAX_CONCURRENT_SENDS.saturating_sub(sending.len());
            if free > 0 {
                let claimed_at = std::time::Instant::now();
                match self
                    .store
                    .claim_push_sends(scope, &platforms, lease, free as i64)
                    .await
                {
                    Ok(rows) => {
                        taken += rows.len();
                        for row in rows {
                            sending.push(self.send_claimed(envelope, row, claimed_at + lease));
                        }
                    }
                    Err(error) => tracing::warn!(%error, "could not read the push outbox"),
                }
            }
            if sending.next().await.is_none() {
                return taken;
            }
        }
    }

    /// Makes one attempt at one claimed alert and records the outcome.
    async fn send_claimed(
        &self,
        envelope: &Envelope,
        row: PushRetryRow,
        lease_end: std::time::Instant,
    ) {
        let data = envelope
            .open_str(&row.sealed, &outbox_aad(row.id, row.device.id))
            .ok()
            .and_then(|plain| serde_json::from_str::<BTreeMap<String, String>>(&plain).ok());
        let next = match data {
            Some(data) => {
                let wanted = if row.kind == AlertKind::Device.as_str() {
                    // The device was approved, removed, or signed in again
                    // with a new code: this code means nothing now.
                    self.sign_in_still_waits(&data).await.then_some(data)
                } else {
                    still_wanted(&row.device, data)
                };
                match wanted {
                    Some(data) => {
                        let result = self
                            .send_once(&row.device, &data, &row.thread_key, row.id)
                            .await;
                        self.settle(&row.device, result, row.attempts, row.expires_at)
                            .await
                    }
                    None => None,
                }
            }
            None => {
                // Sealed under another key (the KEK changed) or damaged: it
                // can never be sent.
                tracing::warn!(device = %row.device.id, "dropped a push alert that cannot be opened");
                None
            }
        };
        self.record_outcome(row.id, next, lease_end).await;
    }

    /// Whether a sign-in alert's approval code, if it has one, is still the
    /// device's pending, unexpired code.
    async fn sign_in_still_waits(&self, data: &BTreeMap<String, String>) -> bool {
        let Some(code) = data.get("approval_code") else {
            return true;
        };
        let Some(device_id) = data
            .get("device_id")
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return false;
        };
        match self.store.pending_approval(device_id).await {
            Ok(Some(pending)) => pending.code == *code && pending.expires_at > Utc::now(),
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(%error, "could not read a device's pending approval");
                false
            }
        }
    }

    /// Stores what one attempt decided: delete the row, or put it back for
    /// `next`.
    ///
    /// The answer is known only here, so a failed write is tried again for as
    /// long as the row is still claimed. Once the claim runs out the row is
    /// treated like a send that never answered and dropped unsent, never sent
    /// twice.
    async fn record_outcome(
        &self,
        id: Uuid,
        next: Option<DateTime<Utc>>,
        lease_end: std::time::Instant,
    ) {
        let mut wait = Duration::from_millis(250);
        loop {
            let stored = match next {
                Some(at) => self.store.reschedule_push_send(id, at).await.map(|kept| {
                    if kept {
                        self.outbox_wake.notify_one();
                    }
                }),
                None => self.store.finish_push_send(id).await,
            };
            let Err(error) = stored else {
                return;
            };
            if std::time::Instant::now() + wait >= lease_end {
                tracing::warn!(%error, "could not record a push attempt; the alert is dropped when its claim runs out");
                return;
            }
            tracing::warn!(%error, "could not record a push attempt; trying again");
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(5));
        }
    }

    /// Makes one attempt at one alert for one phone, within
    /// [`DEVICE_DEADLINE`].
    async fn send_once(
        &self,
        device: &PushDeviceRow,
        data: &BTreeMap<String, String>,
        thread_key: &str,
        id: Uuid,
    ) -> Result<(), SendError> {
        let platform = device_platform(device);
        if !platform_has_sender(platform, self.fcm.configured(), self.apns.configured()) {
            // This phone's platform has no sender on this relay. The other
            // platform's phones still get their alert.
            return Err(SendError::Disabled);
        }
        let message = PushMessage {
            token: &device.token,
            platform,
            package_name: device.package_name.as_deref(),
            data: data.clone(),
        };
        let send = async {
            match platform {
                PushPlatform::Android => self.fcm.send(&message).await,
                PushPlatform::Ios => {
                    let headers = ApnsHeaders {
                        // A later alert for the thread replaces this one on
                        // the phone rather than stacking beside it.
                        collapse_id: (!thread_key.is_empty()).then(|| thread_key.to_string()),
                        apns_id: Some(id),
                    };
                    self.apns
                        .send_alert(
                            message.token,
                            message.package_name,
                            &message.apns_payload(),
                            &headers,
                        )
                        .await
                }
            }
        };
        match tokio::time::timeout(self.device_deadline, send).await {
            Ok(result) => result,
            // No answer in time: the provider may have taken it, so it is
            // not sent again (ADR-219).
            Err(_) => Err(SendError::Failed(
                "the push provider did not answer in time".to_string(),
            )),
        }
    }

    /// Records what one attempt means for the registration, and returns when
    /// to try again, if the alert is worth another attempt.
    ///
    /// Strikes are counted, and cleared, against the registration as it was
    /// sent (its `updated_at`), so the answer to an old send never counts
    /// against a phone that registered again since.
    async fn settle(
        &self,
        device: &PushDeviceRow,
        result: Result<(), SendError>,
        attempts: i32,
        expires_at: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let platform = device_platform(device).as_str();
        match result {
            Ok(()) => {
                // The token works: whatever strikes or dead mark it has,
                // including one another send set meanwhile, no longer hold.
                if let Err(error) = self
                    .store
                    .clear_push_strikes(device.id, device.updated_at)
                    .await
                {
                    tracing::warn!(%error, "could not clear a push registration's strikes");
                }
                None
            }
            Err(SendError::Unregistered) => {
                // Only the registration as it was sent: the phone may have
                // registered again while the answer was on its way.
                if let Err(error) = self
                    .store
                    .delete_push_device_version(device.id, device.updated_at)
                    .await
                {
                    tracing::warn!(%error, "could not delete an unregistered token");
                }
                None
            }
            Err(SendError::Disabled) => None,
            Err(SendError::BadToken(error)) => {
                match self
                    .store
                    .strike_push_device(
                        device.id,
                        device.updated_at,
                        DEAD_TOKEN_STRIKES,
                        DEAD_TOKEN_SPAN,
                    )
                    .await
                {
                    Ok(true) => tracing::warn!(
                        %error,
                        device = %device.id,
                        platform,
                        "the push provider keeps refusing this phone's token; it gets no more alerts until it registers again"
                    ),
                    Ok(false) => tracing::warn!(
                        %error,
                        device = %device.id,
                        platform,
                        "the push provider refused this phone's token"
                    ),
                    Err(store) => tracing::warn!(%store, "could not count a refused push token"),
                }
                None
            }
            Err(SendError::Retry { reason, after }) => {
                let next = Utc::now() + retry_delay(attempts, after);
                if self.envelope.is_some() && attempts < MAX_ATTEMPTS && next < expires_at {
                    tracing::info!(
                        error = %reason,
                        device = %device.id,
                        platform,
                        attempts,
                        "push delivery will be tried again"
                    );
                    Some(next)
                } else {
                    tracing::warn!(
                        error = %reason,
                        device = %device.id,
                        platform,
                        attempts,
                        "push delivery failed; giving up"
                    );
                    None
                }
            }
            Err(SendError::Failed(error)) => {
                tracing::warn!(
                    %error,
                    device = %device.id,
                    platform,
                    "push delivery failed"
                );
                None
            }
        }
    }

    /// Sends the outbox's ready alerts for every account once; returns how
    /// many it took.
    ///
    /// Public so tests can drive the outbox without waiting for its loop.
    pub async fn retry_due(&self) -> usize {
        let Some(envelope) = &self.envelope else {
            return 0;
        };
        self.dispatch(envelope, None).await
    }

    /// [`Self::retry_due`] for one account's alerts only.
    pub async fn retry_due_for(&self, user_id: Uuid) -> usize {
        let Some(envelope) = &self.envelope else {
            return 0;
        };
        self.dispatch(envelope, Some(user_id)).await
    }

    /// Starts the outbox loop, when this service has an outbox.
    ///
    /// It sends alerts as they come due, and wakes early when one is put back
    /// for another attempt. Alerts a previous run of the relay left waiting
    /// are picked up on start. It only looks at phones on a platform this
    /// relay has a sender for; another relay with that sender takes the rest.
    pub fn spawn_outbox(self: &Arc<Self>) -> Option<tokio::task::JoinHandle<()>> {
        self.envelope.as_ref()?;
        let service = Arc::clone(self);
        Some(tokio::spawn(async move {
            loop {
                service.retry_due().await;
                let platforms = service.sender_platforms();
                let wait = match service.store.next_push_send_at(&platforms).await {
                    Ok(Some(at)) => (at - Utc::now())
                        .to_std()
                        .unwrap_or(Duration::ZERO)
                        .min(OUTBOX_POLL),
                    Ok(None) => OUTBOX_POLL,
                    Err(error) => {
                        tracing::warn!(%error, "could not read the push outbox");
                        OUTBOX_POLL
                    }
                };
                // Due now but not taken (another relay is sending that
                // phone's previous alert): look again shortly.
                let wait = wait.max(Duration::from_millis(200));
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = service.outbox_wake.notified() => {}
                }
            }
        }))
    }
}

/// What a waiting alert still has to say to the phone as it is registered now
/// (ADR-269).
///
/// A finish the phone muted meanwhile becomes a clear, or nothing for a group
/// or a build that cannot handle one; a group that holds a failure has the
/// state `failed` and still goes. A clear is dropped when an older build
/// registered since.
fn still_wanted(
    device: &PushDeviceRow,
    data: BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    if is_clear(&data) {
        return device_clears_alerts(device).then_some(data);
    }
    if device.finished
        || data.get("state").map(String::as_str) != Some(AgentAlertState::Completed.as_str())
    {
        return Some(data);
    }
    if !device_clears_alerts(device) {
        return None;
    }
    let thread_id = data.get("thread_id").filter(|id| !id.is_empty())?;
    let machine_id = data.get("machine_id").map_or("", String::as_str);
    Some(clear_data(thread_id, machine_id, data.get("at")?))
}

/// The additional data a sealed outbox row is bound to, so a row cannot be
/// moved to another registration.
fn outbox_aad(id: Uuid, push_device_id: Uuid) -> Vec<u8> {
    format!("rein-push-outbox\n{id}\n{push_device_id}").into_bytes()
}

/// How long to wait before attempt `attempts + 1` (ADR-219).
///
/// The provider's `Retry-After` wins when it sent one; otherwise the wait
/// grows 2 s, 8 s, 30 s, 1 min, then every 2 min.
fn retry_delay(attempts: i32, after: Option<Duration>) -> chrono::Duration {
    const STEPS: [u64; 5] = [2, 8, 30, 60, 120];
    let step = STEPS[(attempts.max(1) as usize - 1).min(STEPS.len() - 1)];
    let wait = after
        .unwrap_or(Duration::from_secs(step))
        .max(Duration::from_secs(1));
    chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::seconds(120))
}

#[cfg(test)]
mod new_sign_in_tests {
    use super::*;

    fn sign_in(name: &str, code: Option<&str>) -> crate::store::NewSignIn {
        crate::store::NewSignIn {
            user_id: Uuid::nil(),
            device_id: Uuid::nil(),
            name: name.into(),
            kind: "mobile".into(),
            approval_code: code.map(str::to_string),
        }
    }

    #[test]
    fn a_new_sign_in_names_the_device_and_how_to_remove_it() {
        let data = new_sign_in_data(&sign_in("Pixel 9", None));
        assert_eq!(data["rein_alert"], "device");
        assert_eq!(data["state"], "new_device");
        assert_eq!(data["title"], "New sign-in to your rein account");
        assert!(data["body"].starts_with("Pixel 9 signed in."));
        assert!(!data.contains_key("approval_code"));
        // No thread: the phone shows the title and body as sent.
        assert!(!data.contains_key("thread_id"));
        assert!(!data.contains_key("thread_title"));
    }

    #[test]
    fn a_waiting_device_carries_its_code() {
        let data = new_sign_in_data(&sign_in("Chrome on Windows", Some("042917")));
        assert_eq!(data["approval_code"], "042917");
        assert!(data["body"].contains("042917"));
    }

    #[test]
    fn a_device_name_is_cleaned_and_capped() {
        let data = new_sign_in_data(&sign_in(&format!("evil\n{}", "x".repeat(200)), None));
        assert!(!data["device_name"].contains('\n'));
        assert_eq!(data["device_name"].chars().count(), 64);
        assert_eq!(
            new_sign_in_data(&sign_in("  ", None))["device_name"],
            "A new device"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(state: AgentAlertState, title: &str) -> MachineActivity {
        MachineActivity::new(
            AgentActivity {
                thread_id: rein_protocol::ThreadId::new_uuid_v7(),
                thread_title: title.to_string(),
                project_name: "proj".to_string(),
                state,
                at: Utc::now(),
                transition: Uuid::now_v7().to_string(),
            },
            None,
        )
    }

    #[test]
    fn a_finish_stops_being_retried_at_its_completion_cutoff() {
        let now = Utc::now();
        let cutoff = Duration::from_secs(120);
        let mut finish = activity(AgentAlertState::Completed, "done");
        // Finished 119 s ago: one second left, however long retries may run.
        finish.at = now - chrono::Duration::seconds(119);
        assert_eq!(
            alert_expiry(AlertKind::Finished, &[finish.clone()], now, cutoff),
            now + chrono::Duration::seconds(1)
        );
        // A generous cutoff is still capped by the finish's retry lifetime.
        finish.at = now;
        assert_eq!(
            alert_expiry(
                AlertKind::Finished,
                &[finish.clone()],
                now,
                Duration::from_secs(3600)
            ),
            now + chrono::Duration::minutes(5)
        );
        // A grouped finish counts from its newest member.
        let mut older = activity(AgentAlertState::Failed, "older");
        older.at = now - chrono::Duration::seconds(110);
        finish.at = now - chrono::Duration::seconds(30);
        assert_eq!(
            alert_expiry(AlertKind::Finished, &[older, finish], now, cutoff),
            now + chrono::Duration::seconds(90)
        );
        // A request for the person has no cutoff: it is still waiting.
        let mut ask = activity(AgentAlertState::Approval, "ask");
        ask.at = now - chrono::Duration::seconds(600);
        assert_eq!(
            alert_expiry(AlertKind::Attention, &[ask], now, cutoff),
            now + chrono::Duration::minutes(10)
        );
    }

    #[test]
    fn an_alert_carries_the_transitions_it_announces() {
        let machine = Uuid::now_v7();
        let one = on_machine(activity(AgentAlertState::Approval, "one"), machine);
        let two = activity(AgentAlertState::Input, "two");
        let done = activity(AgentAlertState::Completed, "done");
        let alerts = grouped_alerts(&[one.clone(), two.clone(), done.clone()]);
        assert_eq!(alerts.len(), 2);
        let now = Utc::now();
        let group = Outgoing::new(&alerts[0].0, &alerts[0].1, now, Duration::from_secs(120));
        assert_eq!(group.kind, AlertKind::Attention);
        // A group names no thread to collapse into, but keeps its members so
        // a waiting copy can still be replaced.
        assert_eq!(group.thread_key, "");
        assert_eq!(
            group.members,
            vec![
                PushAlertMember {
                    thread_id: one.thread_id.to_string(),
                    transition: one.transition_id(),
                    machine_id: Some(machine),
                },
                PushAlertMember {
                    thread_id: two.thread_id.to_string(),
                    transition: two.transition_id(),
                    machine_id: None,
                },
            ]
        );
        let single = Outgoing::new(&alerts[1].0, &alerts[1].1, now, Duration::from_secs(120));
        assert_eq!(single.kind, AlertKind::Finished);
        assert_eq!(single.thread_key, thread_key("", done.thread_id.as_str()));
        assert_eq!(single.members.len(), 1);
    }

    fn on_machine(mut activity: MachineActivity, machine: Uuid) -> MachineActivity {
        activity.machine_id = Some(machine);
        activity
    }

    #[test]
    fn a_replayed_frame_is_the_same_transition() {
        let activity = activity(AgentAlertState::Completed, "one");
        assert_eq!(activity.transition_id(), activity.clone().transition_id());
    }

    fn device(platform: &str) -> PushDeviceRow {
        PushDeviceRow {
            id: Uuid::now_v7(),
            user_id: Uuid::now_v7(),
            device_id: "device-1".to_string(),
            token: "token".to_string(),
            platform: platform.to_string(),
            package_name: None,
            app_version: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            token_strikes: 0,
            finished: true,
            clears: false,
        }
    }

    #[test]
    fn a_muted_phone_gets_everything_but_completed_turns() {
        let phone = device("android");
        let muted = PushDeviceRow {
            finished: false,
            ..device("android")
        };
        let clearing = PushDeviceRow {
            clears: true,
            ..muted.clone()
        };
        let now = Utc::now();
        let outgoing = |activities: &[MachineActivity]| -> Vec<Outgoing> {
            grouped_alerts(activities)
                .iter()
                .map(|(alert, members)| {
                    Outgoing::new(alert, members, now, Duration::from_secs(120))
                })
                .collect()
        };
        for state in [
            AgentAlertState::Working,
            AgentAlertState::Failed,
            AgentAlertState::Approval,
            AgentAlertState::Input,
            AgentAlertState::Limit,
        ] {
            let one = activity(state, "one");
            let alert = Outgoing::new(
                &single(&one, "proj"),
                std::slice::from_ref(&one),
                now,
                Duration::from_secs(120),
            );
            for phone in [&muted, &clearing] {
                let copies = alert.copies_for(phone);
                assert_eq!(copies.len(), 1, "{state:?}");
                assert_eq!(copies[0].data, alert.data, "{state:?}");
            }
        }
        let done = activity(AgentAlertState::Completed, "done");
        let also = activity(AgentAlertState::Completed, "also");
        for finished in [vec![done.clone()], vec![done.clone(), also.clone()]] {
            let alerts = outgoing(&finished);
            assert_eq!(alerts.len(), 1);
            assert!(alerts[0].copies_for(&muted).is_empty());
            assert_eq!(alerts[0].copies_for(&phone)[0].data, alerts[0].data);
            // A build that handles it gets one clear per finished thread.
            let clears = alerts[0].copies_for(&clearing);
            assert_eq!(clears.len(), finished.len());
            for (clear, member) in clears.iter().zip(&finished) {
                assert!(is_clear(&clear.data));
                assert_eq!(clear.data["thread_id"], member.thread_id.to_string());
                assert_eq!(clear.members, vec![member.member()]);
                assert_eq!(clear.kind, AlertKind::Finished);
                assert_eq!(
                    clear.expires_at,
                    member.at + chrono::Duration::seconds(120),
                    "counted from the finish, like the alert"
                );
            }
        }
        // A failure grouped with finishes is told on its own, as that thread's
        // alert; every other phone still gets the group.
        let failed = activity(AgentAlertState::Failed, "failed");
        let alerts = outgoing(&[done.clone(), failed.clone(), also]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].copies_for(&phone)[0].data["count"], "3");
        let copies = alerts[0].copies_for(&muted);
        assert_eq!(copies.len(), 1, "only the failure");
        let copy = copies[0];
        assert_eq!(copy.data["count"], "1");
        assert_eq!(copy.data["state"], "failed");
        assert_eq!(copy.data["thread_id"], failed.thread_id.to_string());
        assert_eq!(copy.thread_key, thread_key("", failed.thread_id.as_str()));
        assert_eq!(copy.members.len(), 1);
        assert_eq!(copy.members[0].transition, failed.transition_id());
        let copies = alerts[0].copies_for(&clearing);
        assert_eq!(copies.len(), 3);
        assert_eq!(copies[0].data, copy.data);
        assert!(copies[1..].iter().all(|copy| is_clear(&copy.data)));
    }

    #[test]
    fn an_alert_is_checked_against_the_phone_as_it_is_registered_now() {
        let phone = device("android");
        let muted = PushDeviceRow {
            finished: false,
            ..device("android")
        };
        let clearing = PushDeviceRow {
            clears: true,
            ..muted.clone()
        };
        let machine = Uuid::now_v7();
        let done = on_machine(activity(AgentAlertState::Completed, "done"), machine);
        let also = activity(AgentAlertState::Completed, "also");
        let failed = activity(AgentAlertState::Failed, "failed");
        let finish = single(&done, "proj").data();
        assert_eq!(still_wanted(&phone, finish.clone()), Some(finish.clone()));
        // Muted while it waited: only a pure finish is held back.
        for data in [
            single(&failed, "proj").data(),
            grouped(&[done.clone(), failed]).data(),
        ] {
            for phone in [&muted, &clearing] {
                assert_eq!(still_wanted(phone, data.clone()), Some(data.clone()));
            }
        }
        assert_eq!(still_wanted(&muted, finish.clone()), None);
        // It becomes the clear it would have been had it been muted earlier.
        let clear = Outgoing::clear(&done, Utc::now(), Duration::from_secs(120)).data;
        assert_eq!(still_wanted(&clearing, finish.clone()), Some(clear.clone()));
        // A group names no thread to clear, nor does a row from a relay that
        // did not say when the finish happened.
        assert_eq!(still_wanted(&clearing, grouped(&[done, also]).data()), None);
        let mut undated = finish;
        undated.remove("at");
        assert_eq!(still_wanted(&clearing, undated), None);
        // A waiting clear never reaches a build that would show it.
        assert_eq!(still_wanted(&clearing, clear.clone()), Some(clear.clone()));
        assert_eq!(still_wanted(&muted, clear), None);
    }

    #[test]
    fn a_clear_carries_the_thread_and_the_time_and_nothing_else() {
        let machine = Uuid::now_v7();
        let done = on_machine(
            activity(AgentAlertState::Completed, "secret title"),
            machine,
        );
        let clear = Outgoing::clear(&done, Utc::now(), Duration::from_secs(120));
        assert_eq!(
            clear.data,
            BTreeMap::from([
                ("at".to_string(), done.at.timestamp_micros().to_string()),
                ("machine_id".to_string(), machine.to_string()),
                ("rein_alert".to_string(), "clear".to_string()),
                ("thread_id".to_string(), done.thread_id.to_string()),
            ])
        );
        // The stamp is the one the thread's own alerts carry.
        assert_eq!(single(&done, "proj").data()["at"], clear.data["at"]);
    }

    #[test]
    fn only_an_android_build_that_said_so_is_sent_a_clear() {
        let says = |platform: &str| PushDeviceRow {
            clears: true,
            ..device(platform)
        };
        assert!(device_clears_alerts(&says("android")));
        assert!(!device_clears_alerts(&device("android")));
        assert!(!device_clears_alerts(&says("ios")));
    }

    #[test]
    fn each_phone_gets_the_sender_for_its_own_platform() {
        assert_eq!(device_platform(&device("android")), PushPlatform::Android);
        assert_eq!(device_platform(&device("ios")), PushPlatform::Ios);
        // A row written before the column existed is an Android install.
        assert_eq!(device_platform(&device("")), PushPlatform::Android);

        assert!(platform_has_sender(PushPlatform::Android, true, false));
        assert!(!platform_has_sender(PushPlatform::Ios, true, false));
        assert!(platform_has_sender(PushPlatform::Ios, false, true));
        assert!(!platform_has_sender(PushPlatform::Android, false, true));
        assert!(!platform_has_sender(PushPlatform::Ios, false, false));
    }

    fn device_at(platform: &str, version: Option<&str>) -> PushDeviceRow {
        PushDeviceRow {
            app_version: version.map(str::to_string),
            ..device(platform)
        }
    }

    #[test]
    fn only_a_new_enough_android_app_is_sent_a_working_frame() {
        let live = |platform: &str, version: Option<&str>| {
            device_shows_live_updates(&device_at(platform, version))
        };
        assert!(live("android", Some("1.0.2")));
        assert!(live("android", Some("1.1.0")));
        assert!(live("android", Some("2.0.0")));
        assert!(live("android", Some("1.0.2-rc.1")));
        // Builds without Live Updates would show "Working" as an alert.
        assert!(!live("android", Some("1.0.1")));
        assert!(!live("android", Some("0.9.9")));
        // No version, or an unreadable one, is an older build.
        assert!(!live("android", None));
        assert!(!live("android", Some("")));
        assert!(!live("android", Some("dev")));
        assert!(!live("android", Some("1.2")));
        // An iPhone has no Live Update, whatever its version.
        assert!(!live("ios", Some("9.9.9")));
    }

    #[test]
    fn a_later_completion_in_the_same_state_is_a_new_transition() {
        let first = activity(AgentAlertState::Completed, "one");
        let mut second = first.clone();
        // Same state and same instant: only the transition id separates them.
        second.transition = Uuid::now_v7().to_string();
        assert_ne!(first.transition_id(), second.transition_id());
    }

    #[test]
    fn a_limit_says_the_agent_stopped() {
        let alert = single(&activity(AgentAlertState::Limit, "one"), "proj");
        assert_eq!(alert.body, "Stopped at a limit");
        assert_eq!(alert.state, AgentAlertState::Limit);
    }

    #[test]
    fn completions_older_than_two_minutes_are_stale() {
        let mut activity = activity(AgentAlertState::Completed, "one");
        activity.at = Utc::now() - chrono::Duration::minutes(3);
        assert!(completion_is_stale(
            &activity,
            Utc::now(),
            Duration::from_secs(120)
        ));
        activity.at = Utc::now() - chrono::Duration::seconds(30);
        assert!(!completion_is_stale(
            &activity,
            Utc::now(),
            Duration::from_secs(120)
        ));
    }

    #[test]
    fn a_waiting_approval_has_no_age_cutoff() {
        let mut activity = activity(AgentAlertState::Approval, "one");
        activity.at = Utc::now() - chrono::Duration::hours(3);
        assert!(!completion_is_stale(
            &activity,
            Utc::now(),
            Duration::from_secs(120)
        ));
    }

    #[test]
    fn two_attention_states_become_one_alert() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Approval, "one"),
            activity(AgentAlertState::Input, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "2 agents need attention");
        assert_eq!(alerts[0].body, "one · two");
        assert_eq!(alerts[0].count, 2);
        assert_eq!(alerts[0].state, AgentAlertState::Input);
    }

    #[test]
    fn a_limit_is_attention() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Limit, "one"),
            activity(AgentAlertState::Approval, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "2 agents need attention");
        assert_eq!(alerts[0].state, AgentAlertState::Approval);
    }

    #[test]
    fn two_completions_become_one_finished_alert() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Completed, "one"),
            activity(AgentAlertState::Failed, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "2 agents finished");
        assert_eq!(alerts[0].state, AgentAlertState::Failed);
    }

    #[test]
    fn a_grouped_alert_names_no_single_thread() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Approval, "one"),
            activity(AgentAlertState::Approval, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].count, 2);
        assert_eq!(alerts[0].thread_id, "", "a group named one thread");
        assert_eq!(alerts[0].data()["thread_id"], "");
    }

    #[test]
    fn a_single_transition_keeps_its_thread_and_link() {
        let one = activity(AgentAlertState::Approval, "one");
        let expected = one.thread_id.to_string();
        let alerts = group_activities(&[one]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "one");
        assert_eq!(alerts[0].body, "Needs approval");
        assert_eq!(alerts[0].thread_id, expected);
    }

    #[test]
    fn attention_and_finishing_stay_separate_groups() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Approval, "one"),
            activity(AgentAlertState::Completed, "two"),
            activity(AgentAlertState::Input, "three"),
            activity(AgentAlertState::Completed, "four"),
        ]);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].title, "2 agents need attention");
        assert_eq!(alerts[1].title, "2 agents finished");
    }

    #[test]
    fn the_grouped_count_counts_threads_not_transitions() {
        let first = activity(AgentAlertState::Approval, "one");
        let mut second = first.clone();
        second.transition = Uuid::now_v7().to_string();
        let alerts = group_activities(&[first.clone(), second]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "one");
        assert_eq!(alerts[0].body, "Needs approval");
        assert_eq!(alerts[0].count, 1);
        assert_eq!(alerts[0].thread_id, first.thread_id.to_string());
    }

    #[test]
    fn a_repeated_thread_does_not_inflate_a_group() {
        let one = activity(AgentAlertState::Completed, "one");
        let two = activity(AgentAlertState::Completed, "two");
        let mut one_again = one.clone();
        one_again.transition = Uuid::now_v7().to_string();
        let alerts = group_activities(&[one, two, one_again]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "2 agents finished");
        assert_eq!(alerts[0].count, 2);
    }

    #[test]
    fn one_window_timer_covers_every_transition_it_collects() {
        let mut group = PendingGroup::default();
        assert_eq!(
            group.push(activity(AgentAlertState::Completed, "one"), true, || 7),
            Some(7)
        );
        assert_eq!(
            group.push(activity(AgentAlertState::Completed, "two"), true, || {
                panic!("a second timer was started for one window")
            }),
            None
        );
        assert_eq!(group.activities.len(), 2);
    }

    #[test]
    fn a_manual_service_never_starts_a_window() {
        let mut group = PendingGroup::default();
        let never = || -> u64 { panic!("a manual service started a window") };
        assert_eq!(
            group.push(activity(AgentAlertState::Completed, "one"), false, never),
            None
        );
        assert_eq!(
            group.push(activity(AgentAlertState::Completed, "two"), false, never),
            None
        );
        assert_eq!(group.activities.len(), 2);
    }

    #[test]
    fn a_window_timer_only_takes_the_group_it_was_started_for() {
        let user = Uuid::now_v7();
        let mut pending: HashMap<Uuid, PendingGroup> = HashMap::new();
        // A turn start took the first window's group; the next group has its
        // own window.
        let next = pending.entry(user).or_default();
        next.push(activity(AgentAlertState::Completed, "c"), true, || 2);
        assert!(take_window(&mut pending, user, 1).is_none());
        assert_eq!(
            pending[&user].activities.len(),
            1,
            "the next group was taken"
        );
        let taken = take_window(&mut pending, user, 2).expect("its own timer takes it");
        assert_eq!(taken.len(), 1);
        assert!(!pending.contains_key(&user));
        // A timer whose group is gone finds nothing.
        assert!(take_window(&mut pending, user, 2).is_none());
    }

    #[test]
    fn push_data_carries_only_the_documented_fields() {
        let alert = single(&activity(AgentAlertState::Completed, "one"), "proj");
        let data = alert.data();
        let keys: Vec<&str> = data.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "at",
                "body",
                "count",
                "h4rn_alert",
                "project",
                "rein_alert",
                "state",
                "thread_id",
                "thread_title",
                "title"
            ]
        );
        assert_eq!(data["rein_alert"], "agent");
        assert_eq!(data["h4rn_alert"], "agent", "a 1.x phone reads this one");
        assert_eq!(data["state"], "completed");
        assert_eq!(data["project"], "proj");
        assert_eq!(data["thread_title"], "one");
    }

    #[test]
    fn a_single_alert_names_the_computer_its_thread_is_on() {
        let machine = Uuid::now_v7();
        let one = on_machine(activity(AgentAlertState::Completed, "one"), machine);
        let alerts = group_activities(&[one]);
        assert_eq!(alerts.len(), 1);
        let data = alerts[0].data();
        assert_eq!(data["machine_id"], machine.to_string());
        let keys: Vec<&str> = data.keys().map(String::as_str).collect();
        assert!(keys.contains(&"machine_id"));
    }

    #[test]
    fn a_grouped_alert_names_no_computer() {
        let laptop = Uuid::now_v7();
        let studio = Uuid::now_v7();
        let alerts = group_activities(&[
            on_machine(activity(AgentAlertState::Completed, "one"), laptop),
            on_machine(activity(AgentAlertState::Completed, "two"), studio),
        ]);
        assert_eq!(alerts.len(), 1);
        assert!(!alerts[0].data().contains_key("machine_id"));
    }

    #[test]
    fn the_same_thread_id_on_two_computers_is_two_threads() {
        // Thread ids are per daemon: one computer's thread must not replace
        // another's in a group because their ids happen to match.
        let first = on_machine(activity(AgentAlertState::Completed, "one"), Uuid::now_v7());
        let mut second = on_machine(activity(AgentAlertState::Completed, "two"), Uuid::now_v7());
        second.thread_id = first.thread_id.clone();
        let alerts = group_activities(&[first, second]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].count, 2);
    }

    #[test]
    fn a_phone_gets_the_raw_title_and_older_apps_keep_the_english_words() {
        // An untitled thread sends an empty title, so the phone says "A
        // thread" in its own language; the English fallback stays in `title`
        // for an app that shows it as sent.
        let alert = single(&activity(AgentAlertState::Approval, "  "), "proj");
        let data = alert.data();
        assert_eq!(data["thread_title"], "");
        assert_eq!(data["title"], "A thread");
        assert_eq!(data["body"], "Needs approval");
        assert!(!data.contains_key("thread_titles"));

        let titled = single(&activity(AgentAlertState::Input, " fix\n the  bug "), "");
        assert_eq!(titled.data()["thread_title"], "fix the bug");
    }

    #[test]
    fn a_group_lists_each_raw_title_once_in_the_body_order() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Completed, "one"),
            activity(AgentAlertState::Failed, ""),
            activity(AgentAlertState::Completed, "one"),
            activity(AgentAlertState::Completed, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        let data = alerts[0].data();
        assert_eq!(data["body"], "one · A thread · two");
        assert_eq!(data["thread_titles"], "one\n\ntwo");
        assert_eq!(data["thread_title"], "");
        assert_eq!(data["count"], "4");
        assert_eq!(data["state"], "failed");
        assert_eq!(data["title"], "4 agents finished");
    }

    #[test]
    fn an_iphone_gets_the_same_wording_fields_as_android() {
        // The extension words an iOS alert from the same fields, and the
        // English alert stays in `aps.alert` (ADR-055).
        let ios = |alert: &PushAlert| {
            PushMessage {
                token: "apns-token",
                platform: PushPlatform::Ios,
                package_name: None,
                data: alert.data(),
            }
            .apns_payload()
        };
        let single = ios(&single(&activity(AgentAlertState::Completed, ""), "proj"));
        assert_eq!(single["thread_title"], "");
        assert_eq!(single["project"], "proj");
        assert_eq!(single["state"], "completed");
        assert_eq!(single["aps"]["alert"]["title"], "A thread");
        assert_eq!(single["aps"]["alert"]["body"], "proj · Finished");
        assert!(single.get("thread_titles").is_none());

        let alerts = group_activities(&[
            activity(AgentAlertState::Approval, "one"),
            activity(AgentAlertState::Input, ""),
        ]);
        let group = ios(&alerts[0]);
        assert_eq!(group["thread_titles"], "one\n");
        assert_eq!(group["count"], "2");
        assert_eq!(group["state"], "input");
        assert_eq!(group["aps"]["alert"]["title"], "2 agents need attention");
    }

    #[test]
    fn a_group_too_large_for_fcm_keeps_only_the_english_body() {
        let long = "x".repeat(MAX_LINE_CHARS);
        let activities: Vec<MachineActivity> = (0..10)
            .map(|index| activity(AgentAlertState::Completed, &format!("{index}{long}")))
            .collect();
        let alerts = group_activities(&activities);
        let data = alerts[0].data();
        assert!(
            !data.contains_key("thread_titles"),
            "a group past the budget still carried its titles twice"
        );
        assert!(data["body"].starts_with("0x"));
        // A small group keeps them.
        let small = group_activities(&activities[..2]);
        assert!(small[0].data().contains_key("thread_titles"));
    }

    #[test]
    fn a_turn_start_is_a_working_update_for_its_own_thread() {
        let activity = activity(AgentAlertState::Working, "one");
        let expected_thread = activity.thread_id.to_string();
        let alert = single(&activity, "proj");
        assert_eq!(alert.state, AgentAlertState::Working);
        assert_eq!(alert.title, "one");
        assert_eq!(alert.body, "proj · Working");
        assert_eq!(alert.project, "proj");
        assert_eq!(alert.thread_id, expected_thread);
        assert_eq!(alert.data()["state"], "working");
    }

    #[test]
    fn a_working_update_is_never_grouped_with_finishing_threads() {
        let alerts = group_activities(&[
            activity(AgentAlertState::Working, "one"),
            activity(AgentAlertState::Completed, "two"),
        ]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "two");
        assert_eq!(alerts[0].body, "proj · Finished");
        assert_eq!(alerts[0].count, 1);
    }

    /// A service whose store never connects; enough for jobs that send nothing.
    fn offline_service() -> Arc<AlertService> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgres://rein@127.0.0.1:1/rein")
            .expect("a well-formed lazy pool URL");
        let http = reqwest::Client::new();
        Arc::new(AlertService::new(
            Store::from_pool(pool),
            Arc::new(FcmClient::disabled(http.clone())),
            Arc::new(ApnsClient::disabled(http)),
            Duration::from_millis(1),
            Duration::from_secs(120),
        ))
    }

    #[tokio::test]
    async fn a_panicking_delivery_leaves_the_queue_draining() {
        let service = offline_service();
        let user_id = Uuid::now_v7();
        let (done, finished) = oneshot::channel();
        // Both land in the same worker's queue before it runs either.
        service.enqueue(user_id, DeliveryJob::Panic);
        service.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities: Vec::new(),
                done: vec![done],
            },
        );
        let delivered = tokio::time::timeout(Duration::from_secs(5), finished).await;
        assert!(
            matches!(delivered, Ok(Ok(()))),
            "the job after a panic was never run"
        );
    }

    #[test]
    fn a_collecting_group_keeps_one_entry_per_thread_and_a_bounded_count() {
        let mut group = PendingGroup::default();
        let first = activity(AgentAlertState::Approval, "one");
        let mut again = first.clone();
        again.state = AgentAlertState::Completed;
        group.push(first, false, || 0);
        group.push(again, false, || 0);
        assert_eq!(group.activities.len(), 1);
        assert_eq!(group.activities[0].state, AgentAlertState::Completed);
        for index in 0..MAX_GROUP_THREADS + 50 {
            group.push(
                activity(AgentAlertState::Completed, &format!("t{index}")),
                false,
                || 0,
            );
        }
        assert_eq!(group.activities.len(), MAX_GROUP_THREADS);
        assert_eq!(
            group.activities.last().unwrap().thread_title,
            format!("t{}", MAX_GROUP_THREADS + 49)
        );
    }

    #[tokio::test]
    async fn a_slow_provider_never_grows_an_accounts_queue_past_its_cap() {
        let service = offline_service();
        let user_id = Uuid::now_v7();
        // Hold the worker: the first job blocks until released.
        let (release, hold) = oneshot::channel::<()>();
        let (started, running) = oneshot::channel::<()>();
        {
            let mut workers = service.workers.lock().unwrap();
            workers.insert(
                user_id,
                AccountQueue {
                    jobs: VecDeque::new(),
                    worker: Some(0),
                },
            );
        }
        let worker = {
            let service = Arc::clone(&service);
            tokio::spawn(async move {
                let _ = started.send(());
                let _ = hold.await;
                service.run_worker(user_id, 0).await;
            })
        };
        running.await.unwrap();
        let mut waiters = Vec::new();
        let first_thread = activity(AgentAlertState::Completed, "first");
        for index in 0..1_000 {
            let (done, finished) = oneshot::channel();
            waiters.push(finished);
            let activities = if index == 0 {
                vec![first_thread.clone()]
            } else {
                vec![activity(AgentAlertState::Completed, &format!("t{index}"))]
            };
            service.enqueue(
                user_id,
                DeliveryJob::Flush {
                    activities,
                    done: vec![done],
                },
            );
            assert!(service.queued_jobs(user_id) <= MAX_QUEUED_JOBS);
        }
        // Flushes were merged, not dropped: the first thread is still queued.
        {
            let workers = service.workers.lock().unwrap();
            let queue = &workers[&user_id].jobs;
            let DeliveryJob::Flush { activities, .. } = &queue[0] else {
                panic!("a flush")
            };
            assert_eq!(activities[0].thread_id, first_thread.thread_id);
            let total: usize = queue
                .iter()
                .map(|job| match job {
                    DeliveryJob::Flush { activities, .. } => activities.len(),
                    _ => 0,
                })
                .sum();
            assert_eq!(total, 1_000, "every transition is still on its way");
        }
        // This service has no database to deliver with; empty the groups so
        // the drain below only proves every waiter is answered.
        for job in &mut service
            .workers
            .lock()
            .unwrap()
            .get_mut(&user_id)
            .unwrap()
            .jobs
        {
            if let DeliveryJob::Flush { activities, .. } = job {
                activities.clear();
            }
        }
        let _ = release.send(());
        for finished in waiters {
            tokio::time::timeout(Duration::from_secs(5), finished)
                .await
                .expect("every waiter is answered")
                .expect("delivered, not dropped");
        }
        worker.await.unwrap();
        assert!(!service.delivery_in_flight(user_id));
    }

    #[tokio::test]
    async fn an_aborted_worker_leaves_no_queue_that_nobody_drains() {
        let service = offline_service();
        let user_id = Uuid::now_v7();
        // A worker stuck on a delivery is aborted (as at shutdown).
        let (_release, hold) = oneshot::channel::<()>();
        service.workers.lock().unwrap().insert(
            user_id,
            AccountQueue {
                jobs: VecDeque::new(),
                worker: Some(0),
            },
        );
        let stuck = {
            let service = Arc::clone(&service);
            tokio::spawn(async move {
                let _guard = WorkerGuard {
                    workers: &service.workers,
                    user_id,
                    token: 0,
                    armed: true,
                };
                let _ = hold.await;
            })
        };
        tokio::task::yield_now().await;
        stuck.abort();
        let _ = stuck.await;
        assert_eq!(service.workers.lock().unwrap()[&user_id].worker, None);

        // The next job starts a new worker, which drains it.
        let (done, finished) = oneshot::channel();
        service.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities: Vec::new(),
                done: vec![done],
            },
        );
        tokio::time::timeout(Duration::from_secs(5), finished)
            .await
            .expect("a job after an aborted worker is delivered")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while service.delivery_in_flight(user_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the queue goes once drained");
    }

    #[tokio::test]
    async fn a_finished_workers_guard_never_clears_the_next_workers_claim() {
        let service = offline_service();
        let user_id = Uuid::now_v7();
        // Worker A drains its queue and removes it, and before its guard
        // runs, a new job makes a new queue with worker B.
        let (done, finished) = oneshot::channel();
        service.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities: Vec::new(),
                done: vec![done],
            },
        );
        finished.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while service.delivery_in_flight(user_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        service.workers.lock().unwrap().insert(
            user_id,
            AccountQueue {
                jobs: VecDeque::new(),
                worker: Some(42),
            },
        );
        // A's guard, even still armed, only clears its own token...
        drop(WorkerGuard {
            workers: &service.workers,
            user_id,
            token: 1,
            armed: true,
        });
        assert_eq!(service.workers.lock().unwrap()[&user_id].worker, Some(42));
        // ...and a disarmed one (a clean exit) touches nothing at all.
        drop(WorkerGuard {
            workers: &service.workers,
            user_id,
            token: 42,
            armed: false,
        });
        assert_eq!(service.workers.lock().unwrap()[&user_id].worker, Some(42));
        // So the next job joins B's queue instead of starting a second
        // worker that would pop the same queue out of order.
        service.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities: Vec::new(),
                done: Vec::new(),
            },
        );
        let workers = service.workers.lock().unwrap();
        assert_eq!(workers[&user_id].worker, Some(42));
        assert_eq!(workers[&user_id].jobs.len(), 1);
    }

    #[test]
    fn a_turn_start_drops_its_threads_request_from_the_collecting_group() {
        let user = Uuid::now_v7();
        let ask = activity(AgentAlertState::Approval, "ask");
        let done = activity(AgentAlertState::Completed, "done");
        let mut run = ask.clone();
        run.state = AgentAlertState::Working;
        let mut pending: HashMap<Uuid, PendingGroup> = HashMap::new();
        let group = pending.entry(user).or_default();
        group.push(ask.clone(), false, || 0);
        group.push(done.clone(), false, || 0);
        // The approval was answered (the turn runs again); the other thread's
        // finish still goes out with it.
        let taken = take_group_with(&mut pending, user, &run).expect("the group");
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].thread_id, done.thread_id);

        // A group that only held the answered request sends nothing.
        let group = pending.entry(user).or_default();
        group.push(ask, false, || 0);
        assert!(take_group_with(&mut pending, user, &run).is_none());
        assert!(!pending.contains_key(&user));
    }

    #[test]
    fn a_finish_in_the_group_still_goes_before_the_next_turn() {
        // ADR-053: the finish of one turn is sent before the next turn's
        // Live Update, not dropped for it.
        let user = Uuid::now_v7();
        let done = activity(AgentAlertState::Completed, "done");
        let mut run = done.clone();
        run.state = AgentAlertState::Working;
        let mut pending: HashMap<Uuid, PendingGroup> = HashMap::new();
        pending
            .entry(user)
            .or_default()
            .push(done.clone(), false, || 0);
        let taken = take_group_with(&mut pending, user, &run).expect("the group");
        assert_eq!(taken, vec![done]);
    }

    #[test]
    fn a_newer_transition_replaces_queued_ones_for_its_thread() {
        let ask = activity(AgentAlertState::Approval, "ask");
        let done = activity(AgentAlertState::Completed, "done");
        let other = activity(AgentAlertState::Input, "other");
        let mut queue: VecDeque<DeliveryJob> = VecDeque::from([
            DeliveryJob::Flush {
                activities: vec![ask.clone(), done.clone(), other.clone()],
                done: Vec::new(),
            },
            DeliveryJob::Working {
                activity: activity(AgentAlertState::Working, "w"),
                before: Some(vec![ask.clone()]),
            },
        ]);
        // The approval was answered: anything later on the thread says so.
        let mut run = ask.clone();
        run.state = AgentAlertState::Working;
        supersede_queued(&mut queue, &[&run]);
        let DeliveryJob::Flush { activities, .. } = &queue[0] else {
            panic!("a flush")
        };
        assert_eq!(activities, &vec![done.clone(), other.clone()]);
        let DeliveryJob::Working { before, .. } = &queue[1] else {
            panic!("a working update")
        };
        assert!(before.is_none(), "an emptied group is no group");

        // A finish is replaced only by a later finish, never by the next
        // turn's start or request (ADR-053).
        let mut again = done.clone();
        again.state = AgentAlertState::Approval;
        let mut start = done.clone();
        start.state = AgentAlertState::Working;
        supersede_queued(&mut queue, &[&again, &start]);
        let DeliveryJob::Flush { activities, .. } = &queue[0] else {
            panic!("a flush")
        };
        assert_eq!(activities, &vec![done.clone(), other.clone()]);
        let mut failed = done.clone();
        failed.state = AgentAlertState::Failed;
        supersede_queued(&mut queue, &[&failed]);
        let DeliveryJob::Flush { activities, .. } = &queue[0] else {
            panic!("a flush")
        };
        assert_eq!(activities, &vec![other]);
    }

    #[tokio::test]
    async fn queueing_a_newer_transition_prunes_the_account_queue() {
        let service = offline_service();
        let user_id = Uuid::now_v7();
        // Hold the queue: a worker that never runs.
        service.workers.lock().unwrap().insert(
            user_id,
            AccountQueue {
                jobs: VecDeque::new(),
                worker: Some(0),
            },
        );
        let ask = activity(AgentAlertState::Approval, "ask");
        service.enqueue(
            user_id,
            DeliveryJob::Flush {
                activities: vec![ask.clone()],
                done: Vec::new(),
            },
        );
        let mut run = ask;
        run.state = AgentAlertState::Working;
        service.enqueue(
            user_id,
            DeliveryJob::Working {
                activity: run,
                before: None,
            },
        );
        let workers = service.workers.lock().unwrap();
        let DeliveryJob::Flush { activities, .. } = &workers[&user_id].jobs[0] else {
            panic!("a flush")
        };
        assert!(
            activities.is_empty(),
            "an approval answered while the queue waited is still queued"
        );
    }

    #[test]
    fn a_thread_key_is_short_stable_and_per_computer() {
        let key = thread_key("machine-a", "thread-1");
        assert_eq!(key.len(), 33);
        assert!(key.len() <= 64, "APNs collapse ids are at most 64 bytes");
        assert!(key.starts_with('t'));
        assert!(key.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert_eq!(key, thread_key("machine-a", "thread-1"));
        assert_ne!(key, thread_key("machine-b", "thread-1"));
        assert_ne!(key, thread_key("machine-a", "thread-2"));
        assert!(!key.contains("thread-1"));
    }

    #[test]
    fn retries_back_off_and_honour_retry_after() {
        let secs = |attempts, after| retry_delay(attempts, after).num_seconds();
        assert_eq!(secs(1, None), 2);
        assert_eq!(secs(2, None), 8);
        assert_eq!(secs(3, None), 30);
        assert_eq!(secs(4, None), 60);
        assert_eq!(secs(5, None), 120);
        assert_eq!(secs(9, None), 120);
        // The provider's own wait wins, longer or shorter.
        assert_eq!(secs(1, Some(Duration::from_secs(300))), 300);
        assert_eq!(secs(4, Some(Duration::from_secs(5))), 5);
        // Never a busy loop.
        assert_eq!(secs(1, Some(Duration::ZERO)), 1);
    }

    #[test]
    fn each_alert_kind_has_its_own_lifetime() {
        assert_eq!(
            AlertKind::of(AgentAlertState::Approval),
            AlertKind::Attention
        );
        assert_eq!(AlertKind::of(AgentAlertState::Limit), AlertKind::Attention);
        assert_eq!(AlertKind::of(AgentAlertState::Failed), AlertKind::Finished);
        assert_eq!(AlertKind::of(AgentAlertState::Working), AlertKind::Working);
        assert!(AlertKind::Attention.lifetime() > AlertKind::Finished.lifetime());
        assert!(AlertKind::Finished.lifetime() > AlertKind::Working.lifetime());
    }

    #[test]
    fn a_full_queue_with_nothing_to_merge_drops_its_oldest_job() {
        let mut queue: VecDeque<DeliveryJob> = (0..MAX_QUEUED_JOBS)
            .map(|index| DeliveryJob::Working {
                activity: activity(AgentAlertState::Working, &format!("w{index}")),
                before: None,
            })
            .collect();
        bound_queue(&mut queue);
        assert_eq!(queue.len(), MAX_QUEUED_JOBS - 1);
        let DeliveryJob::Working { activity, .. } = &queue[0] else {
            panic!("a working update")
        };
        assert_eq!(activity.thread_title, "w1");
    }
}
