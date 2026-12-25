//! Metering, limits and auto-resume wire types (ADR-024).
//!
//! The durable ledger itself lives in `rein-meter`; these types are what a
//! client asks for and what the daemon streams back. Durable thread events
//! still own lifecycle changes (`usage_limit_hit`, `thread_upserted`); the
//! live [`UsageStreamEvent`] frames are ephemeral and carry no sequence number,
//! exactly like [`crate::ProxyEvent`].

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{HarnessKind, RuntimeMode, Usage};
use crate::ids::ThreadId;

/// What a usage query is aggregated over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UsageScope {
    /// One thread.
    Thread,
    /// Every thread whose workspace is `scope_id`.
    Workspace,
    /// This daemon's machine.
    Machine,
    /// Every machine and workspace synced to the account.
    Global,
}

/// How a usage report is broken down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroupBy {
    /// One totals row only.
    None,
    /// One group per thread.
    Thread,
    /// One group per workspace.
    Workspace,
    /// One group per machine.
    Machine,
    /// One group per harness.
    Harness,
    /// One group per model.
    Model,
}

/// Time bucket width for a usage series.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UsageBucket {
    /// Calendar-hour buckets.
    Hour,
    /// Calendar-day buckets.
    Day,
}

/// Half-open time range `[since, until)`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsageRange {
    /// Inclusive lower bound; `None` means the beginning of the ledger.
    pub since: Option<DateTime<Utc>>,
    /// Exclusive upper bound; `None` means now.
    pub until: Option<DateTime<Utc>>,
}

/// Normalized counters for one row, group or bucket.
///
/// `input_tokens` includes cached input, matching [`Usage`]. Cached read and
/// creation are reported separately for cost reconciliation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageTotals {
    /// Prompt tokens, including cached input.
    #[ts(type = "number")]
    pub input_tokens: u64,
    /// Completion tokens.
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Input tokens served from cache.
    #[ts(type = "number")]
    pub cached_input_tokens: u64,
    /// Input tokens written to the provider's cache.
    #[ts(type = "number")]
    pub cached_creation_tokens: u64,
    /// Cost in millionths of a US dollar.
    #[ts(type = "number")]
    pub cost_micros: u64,
    /// Mean time to first token across metered turns.
    #[ts(type = "number")]
    pub ttft_ms: u64,
    /// Mean output tokens per generation second, excluding tool time.
    pub tps: f64,
    /// Sum of turn wall-clock time.
    #[ts(type = "number")]
    pub wall_ms: u64,
    /// Sum of generation time, excluding tool time.
    #[ts(type = "number")]
    pub generation_ms: u64,
    /// Wall time during which a turn was running.
    #[ts(type = "number")]
    pub active_ms: u64,
    /// Time between the first and last turn with no turn running.
    #[ts(type = "number")]
    pub idle_ms: u64,
    /// First start to last completion across the queried threads.
    #[ts(type = "number")]
    pub runtime_ms: u64,
    /// Number of metered turns counted.
    #[ts(type = "number")]
    pub turns: u64,
}

/// One group in a usage report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageGroup {
    /// Stable key: thread id, workspace path, model id, harness slug or machine.
    pub key: String,
    /// Aggregated counters.
    pub totals: UsageTotals,
}

/// One time bucket in a usage series.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageBucketPoint {
    /// Inclusive bucket start.
    pub start: DateTime<Utc>,
    /// Exclusive bucket end.
    pub end: DateTime<Utc>,
    /// Aggregated counters.
    pub totals: UsageTotals,
}

/// One stacked series: a group key and its aligned bucket points.
///
/// A chart needs the same time axis for every stack, so every series in one
/// report has exactly the buckets in `UsageReport::buckets`; a key with no
/// rows in a bucket carries a defaulted [`UsageTotals`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageSeries {
    /// Stable group key, matching the `series_group_by` breakdown.
    pub key: String,
    /// Buckets for this key, aligned with the report's buckets.
    pub points: Vec<UsageBucketPoint>,
}

/// A complete usage report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageReport {
    /// Scope the query used.
    pub scope: UsageScope,
    /// Scope id for thread and workspace queries.
    pub scope_id: Option<String>,
    /// Range actually applied.
    pub range: UsageRange,
    /// Grouping applied.
    pub group_by: UsageGroupBy,
    /// Bucket width, when a series was requested.
    pub bucket: Option<UsageBucket>,
    /// Grouping applied to [`Self::series`], when one was requested.
    pub series_group_by: Option<UsageGroupBy>,
    /// Account-wide totals for the scope.
    pub totals: UsageTotals,
    /// Time series, oldest first.
    pub buckets: Vec<UsageBucketPoint>,
    /// Stacked series, one per `series_group_by` key, aligned with `buckets`.
    pub series: Vec<UsageSeries>,
    /// Breakdowns, sorted by key.
    pub groups: Vec<UsageGroup>,
    /// The model merges this report applied, member model id to the name of
    /// the row it was counted in, so a page labels each merged row with the
    /// members its numbers hold. Empty unless the query asked for
    /// `merge_models`, and from a daemon that predates merging.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    #[ts(optional, as = "Option<std::collections::BTreeMap<String, String>>")]
    pub merged: std::collections::BTreeMap<String, String>,
}

/// Where a row's cost number came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// The harness reported a cost for the turn.
    HarnessReported,
    /// Estimated from the price table.
    PriceTable,
    /// Reported by the proxy's performance API.
    ProxyReported,
    /// No price is known; the cost is zero, not free.
    Unknown,
}

/// Whether a row came from rein's own stream observation or the proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UsageProvenance {
    /// Observed from harness stream events.
    SelfMetered,
    /// Enrichment from CLIProxyAPI `/v8/management/performance`.
    ProxyReported,
}

/// Where a limit observation came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    /// A harness reported the limit.
    Harness,
    /// The proxy's credential cooldown list reported it.
    Proxy,
    /// A provider account report.
    Provider,
}

/// One observed usage limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LimitStatus {
    /// Thread the limit applies to, when scoped.
    pub thread_id: Option<ThreadId>,
    /// Harness that hit the limit.
    pub harness: Option<HarnessKind>,
    /// Provider/account label, never a secret.
    pub account: Option<String>,
    /// Provider name such as `anthropic`.
    pub provider: Option<String>,
    /// Model that hit the limit.
    pub model: Option<String>,
    /// When the provider resets, if it said.
    pub reset_at: Option<DateTime<Utc>>,
    /// Human-readable provider message.
    pub message: Option<String>,
    /// Consumed units, when the provider reports a budget.
    #[ts(type = "number")]
    pub consumed: Option<u64>,
    /// Known budget, when the provider reports one.
    #[ts(type = "number")]
    pub limit: Option<u64>,
    /// When rein observed it.
    pub observed_at: DateTime<Utc>,
    /// Where the observation came from.
    pub source: LimitSource,
}

/// Compact limit state carried on a thread summary.
///
/// The inbox renders "Limit resets 14:32" without opening the thread, so the
/// full [`LimitStatus`] is too heavy; this keeps only the fields the row uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LimitBrief {
    /// Harness that hit the limit, when known.
    pub harness: Option<HarnessKind>,
    /// When the provider resets, when it said.
    pub reset_at: Option<DateTime<Utc>>,
    /// Human-readable provider message.
    pub message: Option<String>,
}

/// Auto-resume policy shared by every thread unless overridden.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AutoResumePolicy {
    /// Try a failover model from the active proxy profile when the reset fires.
    pub failover: bool,
    /// Longest wait rein will schedule; unknown reset times are retried within it.
    #[ts(type = "number")]
    pub max_wait_ms: u64,
    /// Prompt sent to the resumed session.
    pub prompt: String,
    /// Random jitter added to a provider reset so many threads do not stampede.
    #[ts(type = "number")]
    pub jitter_ms: u64,
}

/// The default prompt sent when a scheduled thread resumes.
pub const DEFAULT_RESUME_PROMPT: &str = "The usage limit reset. Continue the work from where you stopped; do not repeat completed steps.";

impl Default for AutoResumePolicy {
    fn default() -> Self {
        Self {
            failover: false,
            max_wait_ms: 6 * 60 * 60 * 1000,
            prompt: DEFAULT_RESUME_PROMPT.to_owned(),
            jitter_ms: 5_000,
        }
    }
}

/// Where a schedule is in its lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ResumeState {
    /// Armed and waiting for `resume_at`.
    Scheduled,
    /// Waiting on an unknown reset; rein retries with capped backoff.
    Waiting,
    /// Fired and a resumed turn was started.
    Fired,
    /// Cancelled by the user or because the thread ended.
    Cancelled,
    /// The maximum wait elapsed without a usable provider reset.
    Exhausted,
}

/// A visible failover decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ResumeFailover {
    /// Replacement model.
    pub model: String,
    /// Credential/account to prefer, when the proxy picked one.
    pub account: Option<String>,
    /// [`Self::account`] as a person would read it.
    #[serde(default)]
    pub account_label: Option<String>,
    /// Why it was chosen.
    pub reason: String,
}

/// Where a limit-hit thread could go instead of waiting for its reset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FailoverOptions {
    /// Thread the options are for.
    pub thread_id: ThreadId,
    /// The model the thread is on now.
    pub current_model: String,
    /// What the daemon would pick; the head of `options`.
    pub default: Option<crate::proxy::ProxyFailoverChoice>,
    /// Every eligible model and account, best first.
    pub options: Vec<crate::proxy::ProxyFailoverChoice>,
    /// Why there are no options, when there are none ("No proxy profile
    /// serves Claude Code", "Every other model is cooling down").
    pub unavailable: Option<String>,
}

/// The authority an outside grant carries into work that can start a turn later.
///
/// A grant is a `(client, token family, ceiling)` triple: which client asked,
/// which of its token families is the credential, and the most autonomy the
/// work it asked for may run with. Work that outlives the request that created
/// it (a parked prompt, a resume schedule, a PR watch, a delegated child) keeps
/// this, and the family is re-checked when the turn is actually delivered.
///
/// The family never reaches a client: a [`ResumeSchedule`] omits it on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkGrant {
    /// Public client id of the grant that asked for the work.
    pub client_id: String,
    /// The token family the work was asked under. Daemon-internal.
    pub family: String,
    /// The most autonomy the work may run with.
    #[serde(default)]
    pub ceiling: Option<RuntimeMode>,
}

/// One persisted auto-resume schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ResumeSchedule {
    /// Stable schedule id (`sched_*`).
    pub schedule_id: String,
    /// Thread that will resume.
    pub thread_id: ThreadId,
    /// When the schedule was armed.
    pub scheduled_at: DateTime<Utc>,
    /// When rein will try to resume.
    pub resume_at: DateTime<Utc>,
    /// Attempt number, starting at zero.
    #[ts(type = "number")]
    pub attempt: u32,
    /// Current state.
    pub state: ResumeState,
    /// Why this time was chosen, written for the user.
    pub reason: String,
    /// Prompt sent on resume.
    pub prompt: String,
    /// The most autonomy the turn that reported the limit was allowed.
    ///
    /// It lives on the schedule itself, in the same write that arms it, so a
    /// resume can never run at a wider mode than the work it continues -- even
    /// when the daemon stops before any other record is updated.
    #[serde(default)]
    pub mode_ceiling: Option<RuntimeMode>,
    /// The exact grant that asked for the turn this schedule continues.
    ///
    /// Daemon state, never part of a schedule a client reads: the resuming turn
    /// must re-check that this token family is still live, and the policy prompt
    /// that fires is the same work the grant asked for.
    #[serde(skip)]
    #[ts(skip)]
    pub grant: Option<WorkGrant>,
    /// Failover choice, when one was made.
    pub failover: Option<ResumeFailover>,
    /// Last resume error, when a previous attempt failed.
    pub last_error: Option<String>,
}

/// Limits plus the auto-resume policy in force.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct LimitsReport {
    /// Known limits, newest first.
    pub limits: Vec<LimitStatus>,
    /// Current policy.
    pub policy: AutoResumePolicy,
}

/// How much is left on every account a harness on this host uses.
///
/// Not to be confused with [`LimitsReport`], which lists limits a turn
/// actually hit. This is a live read of each account's plan allowance: the
/// local harness CLIs for harnesses that run on their own account, and each
/// CLIProxyAPI profile's credentials for harnesses routed through it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct AccountLimitsReport {
    /// One entry per source, local first, then proxy profiles that serve a
    /// harness, then profiles no harness routes through.
    #[serde(default)]
    pub sources: Vec<AccountLimitSource>,
    /// When the daemon assembled this report.
    #[serde(default)]
    pub checked_at: DateTime<Utc>,
    /// Whether other machines' accounts could be gathered through
    /// rein-connect (ADR-065). `None` from a daemon that predates it, and in
    /// a machine's own snapshot as stored on connect.
    #[serde(default)]
    pub remote_state: Option<AccountLimitsRemoteState>,
    /// Connect could be read but refused or missed this machine's last
    /// snapshot, so other machines may not list its accounts. `false` from
    /// a daemon that predates it, and in a stored snapshot.
    #[serde(default)]
    pub share_failed: bool,
    /// The daemon's proxy configuration revision this report was checked
    /// against (the one [`crate::ProxyEvent::ProfilesChanged`] carries): a
    /// client that has seen a later edit knows the report predates it.
    /// Absent (0) from a daemon that predates it, and in a stored snapshot.
    #[serde(default, skip_serializing_if = "is_zero")]
    #[ts(as = "Option<f64>", optional)]
    pub config_revision: u64,
}

/// serde's `skip_serializing_if` passes a reference.
fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Whether a report includes the user's other machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitsRemoteState {
    /// Connect answered; every other machine's latest snapshot is merged in
    /// (there may be none).
    Ok,
    /// This daemon is not signed in to rein-connect; only this machine is
    /// shown.
    SignedOut,
    /// Connect could not be reached or failed; only this machine is shown.
    Unreachable,
    /// The connect server predates shared account limits; only this machine
    /// is shown until it is updated.
    Unsupported,
}

/// A machine an account or source was seen on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountLimitMachine {
    /// The connect machine id; empty for this machine when the daemon is
    /// not signed in to connect.
    #[serde(default)]
    pub id: String,
    /// The machine's name in connect; empty when unknown. Clients call the
    /// answering daemon's own machine "This machine" whatever this says.
    #[serde(default)]
    pub label: String,
    /// `true` for the machine whose daemon assembled the report.
    #[serde(default)]
    pub local: bool,
    /// When that machine last read the account (or the source).
    #[serde(default)]
    pub observed_at: DateTime<Utc>,
}

/// Another source an account was also found in, besides the one it is
/// listed under.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountLimitSighting {
    /// That source's id (`local` or a proxy profile id, unique per machine).
    #[serde(default)]
    pub source_id: String,
    /// Local CLIs or a proxy profile.
    #[serde(default)]
    pub kind: AccountLimitSourceKind,
    /// The proxy profile's name; empty for a local source.
    #[serde(default)]
    pub label: String,
    /// The machine that source belongs to.
    #[serde(default)]
    pub machine: AccountLimitMachine,
}

/// A stable reason behind an account's state, for clients to word
/// themselves; [`AccountLimit::detail`] stays the English diagnostic.
///
/// Every code names a failure that reading again cannot fix (it needs the
/// person: a sign-in, an upgrade, a new key), so the daemon's background
/// reads never retry an account that carries one.
///
/// A code added later reads as [`Self::Unknown`] on an older peer instead of
/// failing the whole report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitDetailCode {
    /// The CLI's saved sign-in has expired and rein cannot renew it; using
    /// the harness once renews it (Antigravity).
    SignInExpired,
    /// The CLI is too old to report its limits; upgrading it does.
    CliTooOld,
    /// The provider or the proxy rejected the key the read used.
    KeyRejected,
    /// The proxy holds more credentials than one read covers; this one was
    /// listed but not read.
    TooManyAccounts,
    /// A code this client does not know yet.
    Unknown,
}

impl<'de> Deserialize<'de> for AccountLimitDetailCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = String::deserialize(deserializer)?;
        Ok(match code.as_str() {
            "sign_in_expired" => Self::SignInExpired,
            "cli_too_old" => Self::CliTooOld,
            "key_rejected" => Self::KeyRejected,
            "too_many_accounts" => Self::TooManyAccounts,
            _ => Self::Unknown,
        })
    }
}

/// How often the daemon reads every account in the background.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitsInterval {
    /// Never in the background; only when the Usage page asks.
    Off,
    /// Every minute.
    OneMinute,
    /// Every five minutes (the default).
    #[default]
    FiveMinutes,
    /// Every fifteen minutes.
    FifteenMinutes,
}

impl AccountLimitsInterval {
    /// The wait between background reads, or `None` when off.
    pub fn period(self) -> Option<std::time::Duration> {
        let minutes = match self {
            Self::Off => return None,
            Self::OneMinute => 1,
            Self::FiveMinutes => 5,
            Self::FifteenMinutes => 15,
        };
        Some(std::time::Duration::from_secs(minutes * 60))
    }
}

/// A price the person set for one model, in millionths of a US dollar per
/// million tokens (so `3_000_000` is $3 per million).
///
/// It replaces both the built-in price table and a harness-reported cost for
/// that model, for past turns as well as new ones. A cache rate left unset
/// costs what plain input costs; `0` makes those tokens free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelPriceOverride {
    /// Uncached input (prompt) tokens.
    #[ts(type = "number")]
    pub input_per_million: u64,
    /// Output tokens, reasoning included.
    #[ts(type = "number")]
    pub output_per_million: u64,
    /// Input read from the provider's cache; the input rate when unset.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub cache_read_per_million: Option<u64>,
    /// Input written to the provider's cache; the input rate when unset.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub cache_write_per_million: Option<u64>,
}

/// One model the Usage page can set a price for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsagePriceModel {
    /// Model id exactly as the ledger records it.
    pub model: String,
    /// What the built-in table charges for it, when it knows the model.
    pub builtin: Option<ModelPriceOverride>,
    /// Whether the ledger has turns for it (its id trimmed), as opposed to a
    /// model listed only for its custom price, hidden or merged setting. The
    /// merge rules join only a model that ran to a row named after it.
    /// `false` from a daemon that predates it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub ran: bool,
}

/// This machine's custom model prices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsagePrices {
    /// Custom prices, keyed by model id.
    pub overrides: std::collections::BTreeMap<String, ModelPriceOverride>,
    /// Models that ran here, have a custom price, are hidden or are merged,
    /// sorted by id.
    pub models: Vec<UsagePriceModel>,
    /// Whether this connection may change the prices (it holds `admin`).
    pub editable: bool,
    /// Models hidden from the Usage page's model lists, sorted. Their turns
    /// still count in every total. Empty from a daemon that predates them.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub hidden: std::collections::BTreeSet<String>,
    /// Models merged into one row of the Usage page's "By model" list: each
    /// member model id to its row's name (a member's own id or a name the
    /// person chose). Merging is only a view: totals and prices stay per
    /// exact model id. Absent from a daemon that predates merging.
    #[serde(default)]
    #[ts(optional, as = "Option<std::collections::BTreeMap<String, String>>")]
    pub merged: std::collections::BTreeMap<String, String>,
}

/// What one merge change did to one model's row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelMergeChange {
    /// The row it was counted in before, or `None` when it was in none.
    pub before: Option<String>,
    /// The row it is counted in now, or `None` when it is in none.
    pub after: Option<String>,
}

/// This machine's account-limit settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountLimitsSettings {
    /// How often every account is read in the background.
    #[serde(default)]
    pub refresh_interval: AccountLimitsInterval,
}

/// Where a set of accounts is read from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitSourceKind {
    /// The harness CLIs on this host, each on its own signed-in account.
    #[default]
    Local,
    /// A CLIProxyAPI profile and the credentials it holds.
    Proxy,
}

/// Whether a source could be read at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitSourceState {
    /// Read; each account carries its own state.
    #[default]
    Ok,
    /// The proxy profile has no management key, which listing its
    /// credentials needs.
    ManagementKeyMissing,
    /// The proxy rejected the profile's management key.
    ManagementKeyRejected,
    /// The source could not be reached.
    Unreachable,
    /// The source cannot report accounts (for example, its management API
    /// is disabled or predates credential listing).
    Unsupported,
}

/// One place accounts are read from: this host's harness CLIs or one
/// CLIProxyAPI profile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct AccountLimitSource {
    /// `local` for this host's CLIs, else the proxy profile id.
    #[serde(default)]
    pub id: String,
    /// Local CLIs or a proxy profile.
    #[serde(default)]
    pub kind: AccountLimitSourceKind,
    /// The proxy profile's name; empty for the local source, which the
    /// client names itself.
    #[serde(default)]
    pub label: String,
    /// The installed harnesses whose traffic this source serves; empty for
    /// a proxy profile no harness routes through.
    #[serde(default)]
    pub harnesses: Vec<HarnessKind>,
    /// Whether the source could be read.
    #[serde(default)]
    pub state: AccountLimitSourceState,
    /// Plain English diagnostic when the source is not `ok`; never a
    /// secret or a provider response body.
    #[serde(default)]
    pub detail: Option<String>,
    /// The accounts read from this source.
    #[serde(default)]
    pub accounts: Vec<AccountLimit>,
    /// When this source was read; older than the report when it came from
    /// the cache.
    #[serde(default)]
    pub checked_at: DateTime<Utc>,
    /// The machine this source belongs to; `None` for the answering
    /// daemon's own sources.
    #[serde(default)]
    pub machine: Option<AccountLimitMachine>,
    /// For a proxy profile on a remote (non-loopback) endpoint, a hash of
    /// that endpoint: two machines' profiles with the same `hub` read the
    /// same proxy and are shown once. `None` for a local source and a
    /// machine-local proxy (loopback or wildcard address).
    #[serde(default)]
    pub hub: Option<String>,
    /// `true` when this came from another machine's snapshot that is more
    /// than 15 minutes old.
    #[serde(default)]
    pub stale: bool,
    /// `true` when the snapshot this came from was cut to connect's caps and
    /// left some of the source's accounts out: a credential missing from it
    /// may still be on the proxy. Absent (false) from an older daemon.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub partial: bool,
}

/// What could be learned about one account's limits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitState {
    /// Read; [`AccountLimit::windows`] holds what was reported.
    #[default]
    Ok,
    /// The account has no plan limits (an API key, a cloud provider or a
    /// gateway billed per use).
    NoPlanLimits,
    /// The harness is installed but not signed in.
    SignedOut,
    /// The proxy credential is disabled; it was not probed.
    Disabled,
    /// The read failed; [`AccountLimit::detail`] says how.
    Error,
    /// The provider offers no way to read its limits.
    Unsupported,
}

/// One account and how much of its allowance is left.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct AccountLimit {
    /// The harness slug for a local account, the credential's
    /// `auth_index` for a proxy account.
    #[serde(default)]
    pub id: String,
    /// Provider as the source names it: `codex`, `claude`, `antigravity`,
    /// or a plugin provider.
    #[serde(default)]
    pub provider: String,
    /// The harness this account serves: always set for a local account,
    /// set for a proxy account when the provider maps to one harness.
    #[serde(default)]
    pub harness: Option<HarnessKind>,
    /// The account's email, else the credential's label or file name.
    /// Never a secret.
    #[serde(default)]
    pub label: Option<String>,
    /// The plan as the provider reports it ("Plus", "Max", ...).
    #[serde(default)]
    pub plan: Option<String>,
    /// What could be read.
    #[serde(default)]
    pub state: AccountLimitState,
    /// Plain English diagnostic (an HTTP status, a CLI error); never a
    /// secret or a provider response body.
    #[serde(default)]
    pub detail: Option<String>,
    /// The allowance windows, in the provider's order.
    #[serde(default)]
    pub windows: Vec<LimitWindow>,
    /// The latest active CLIProxyAPI cooldown on this credential.
    #[serde(default)]
    pub cooling_until: Option<DateTime<Utc>>,
    /// Codex rate-limit reset credits available, when reported.
    #[serde(default)]
    pub reset_credits: Option<u32>,
    /// When this account was read.
    #[serde(default)]
    pub checked_at: DateTime<Utc>,
    /// An opaque, stable key for the account itself, the same on every
    /// machine and source that sees it: a hash of the provider family and
    /// email (plus the ChatGPT workspace for Codex), or a provider
    /// fingerprint (OpenCode Go key, Google account). Never a secret.
    /// `None` when nothing identifies the account; such entries are never
    /// merged.
    #[serde(default)]
    pub identity: Option<String>,
    /// A stable reason for [`Self::state`] a client can word itself.
    #[serde(default)]
    pub detail_code: Option<AccountLimitDetailCode>,
    /// Every machine this account was seen on, this machine first, each
    /// with when it was last read there. Filled when the daemon merges
    /// machines and sources; empty in a machine's own snapshot.
    #[serde(default)]
    pub machines: Vec<AccountLimitMachine>,
    /// The other sources (on this or another machine) the same account was
    /// found in; the entry is listed once, under its first source.
    #[serde(default)]
    pub also_in: Vec<AccountLimitSighting>,
    /// Other identities the reader also knows this account by, such as the
    /// email key of an Antigravity account named by its Google account. The
    /// merge uses them to list an account once when another reading only
    /// knows the weaker key (an expired sign-in that can only name its
    /// email). Hashes like [`Self::identity`]; never a secret.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The machine whose reading is shown and the moment that reading
    /// describes. Filled when the daemon merges machines and sources; `None`
    /// in a machine's own snapshot.
    #[serde(default)]
    pub read_on: Option<AccountLimitMachine>,
    /// The reading shown is old: it comes from another machine's snapshot
    /// that is old (connect calls it stale, or connect is unreachable and the
    /// last good one stands in), or it is a machine's last good read standing
    /// in for a read that just failed. In a machine's own snapshot it is set
    /// only for such a stand-in, which is shared as an error row (see
    /// [`Self::last_good_windows`]).
    #[serde(default)]
    pub stale: bool,
    /// In a shared snapshot, the windows of the last good read that stands
    /// in for a failed one. The row itself is shared as `error` with no
    /// windows, so a reader older than this field shows the failure rather
    /// than old bars as fresh; a newer reader puts these back as the row's
    /// windows, marked stale. Empty everywhere else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<LimitWindow>>", optional)]
    pub last_good_windows: Vec<LimitWindow>,
}

/// The span an allowance window covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LimitWindowKind {
    /// A short rolling session window (Codex and Claude's five hours).
    Session,
    /// A daily allowance.
    Daily,
    /// A weekly allowance.
    Weekly,
    /// A monthly allowance or spend cap.
    Monthly,
    /// A credit or currency balance.
    Credits,
    /// Anything else, named by [`LimitWindow::label`]. A kind a newer
    /// computer reports that this build does not know reads as this, so the
    /// window still shows under its label.
    #[default]
    #[serde(other)]
    Other,
}

/// One allowance window on an account.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct LimitWindow {
    /// Stable id within the account: `five_hour`, `seven_day`,
    /// `seven_day:<model>`, `credits:<key>`, and so on.
    #[serde(default)]
    pub id: String,
    /// The span the window covers.
    #[serde(default)]
    pub kind: LimitWindowKind,
    /// The provider's own name for it (a model scope, a plugin metric);
    /// clients localise known ids and kinds themselves.
    #[serde(default)]
    pub label: Option<String>,
    /// How much is used, 0 to 100.
    #[serde(default)]
    pub used_percent: Option<f64>,
    /// Amount used, for a credit or currency metric.
    #[serde(default)]
    pub used: Option<f64>,
    /// The allowance, for a credit or currency metric.
    #[serde(default)]
    pub limit: Option<f64>,
    /// Unit of [`Self::used`] and [`Self::limit`] (a currency code or a
    /// provider unit).
    #[serde(default)]
    pub unit: Option<String>,
    /// The window's length in minutes, when known.
    #[serde(default)]
    pub window_minutes: Option<u32>,
    /// When the window resets, when known.
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
    /// `true` when this is a passive snapshot of the headers on the last
    /// proxied response rather than a live read.
    #[serde(default)]
    pub observed: bool,
    /// When that snapshot was taken.
    #[serde(default)]
    pub observed_at: Option<DateTime<Utc>>,
}

/// Scheduled resumes and the limit history behind them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct Resets {
    /// Every persisted schedule, newest first.
    pub schedules: Vec<ResumeSchedule>,
    /// Observed limit hits, newest first.
    pub history: Vec<LimitStatus>,
}

/// The largest account-limits snapshot connect stores, in bytes of JSON. A
/// daemon trims its own snapshot to these limits before pushing it.
pub const ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES: usize = 256 * 1024;
/// At most this many sources in one snapshot.
pub const ACCOUNT_LIMITS_MAX_SOURCES: usize = 64;
/// At most this many accounts in one source of a snapshot.
pub const ACCOUNT_LIMITS_MAX_ACCOUNTS: usize = 256;
/// At most this many windows on one account of a snapshot.
pub const ACCOUNT_LIMITS_MAX_WINDOWS: usize = 64;
/// At most this many aliases on one account of a snapshot.
pub const ACCOUNT_LIMITS_MAX_ALIASES: usize = 8;
/// At most this many characters in any one text field of a snapshot.
pub const ACCOUNT_LIMITS_MAX_TEXT: usize = 512;

/// One machine's latest account-limits snapshot as connect returns it
/// (`GET /v1/account-limits`, ADR-065).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountLimitsMachineSnapshot {
    /// The machine that pushed it.
    #[serde(default)]
    pub machine_id: String,
    /// The machine's name in connect.
    #[serde(default)]
    pub machine_name: String,
    /// When connect stored it.
    #[serde(default)]
    pub received_at: DateTime<Utc>,
    /// `true` when older than 15 minutes.
    #[serde(default)]
    pub stale: bool,
    /// The machine's own sources, as it read them.
    #[serde(default)]
    pub report: AccountLimitsReport,
}

/// Every machine's latest account-limits snapshot for the signed-in user.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountLimitsSnapshots {
    /// One entry per machine with a snapshot from the last 24 hours, oldest
    /// machine first.
    #[serde(default)]
    pub machines: Vec<AccountLimitsMachineSnapshot>,
}

impl AccountLimitsSnapshots {
    /// Reads connect's reply the way [`AccountLimitsReport::from_value_lenient`]
    /// reads one report: a machine, source, account, harness or window that
    /// this build cannot read (a newer rein on another computer reports a
    /// harness, state or window kind this one does not know) is left out, and
    /// every other machine's limits still show. Fails only when the reply is
    /// not JSON or not this shape at all.
    pub fn from_slice_lenient(bytes: &[u8]) -> Result<(Self, LenientSkips), serde_json::Error> {
        let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
        let machines = take_items(&mut value, "machines");
        let mut snapshots: Self = serde_json::from_value(value)?;
        let mut skips = LenientSkips::default();
        for mut machine in machines {
            let report = machine
                .as_object_mut()
                .and_then(|object| object.remove("report"))
                .unwrap_or(serde_json::Value::Null);
            let Ok(mut snapshot) = serde_json::from_value::<AccountLimitsMachineSnapshot>(machine)
            else {
                skips.machines += 1;
                continue;
            };
            if !report.is_null() {
                match AccountLimitsReport::lenient(report, &mut skips) {
                    Some(report) => snapshot.report = report,
                    None => {
                        skips.machines += 1;
                        continue;
                    }
                }
            }
            snapshots.machines.push(snapshot);
        }
        Ok((snapshots, skips))
    }
}

/// What a lenient decode left out because this build could not read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LenientSkips {
    /// Whole machine snapshots left out. Only counts are kept: a caller logs
    /// them, and a machine's name is the person's own text.
    pub machines: usize,
    /// Sources, accounts, harnesses and windows left out inside readable
    /// reports.
    pub items: usize,
}

impl LenientSkips {
    /// Whether nothing was left out.
    pub fn is_empty(&self) -> bool {
        self.machines == 0 && self.items == 0
    }
}

impl AccountLimitsReport {
    /// Reads a shared account-limits report (one machine's snapshot) leaving
    /// out what this build cannot read instead of rejecting all of it: a
    /// source or account whose kind, state or harness is newer than this
    /// build, a harness it lists, and a window of a newer kind. Fails only
    /// when the report itself is not readable.
    pub fn from_value_lenient(
        value: serde_json::Value,
    ) -> Result<(Self, LenientSkips), serde_json::Error> {
        let mut skips = LenientSkips::default();
        let mut value = value;
        let sources = take_items(&mut value, "sources");
        let mut report: Self = serde_json::from_value(value)?;
        report.sources = sources
            .into_iter()
            .filter_map(|source| lenient_source(source, &mut skips))
            .collect();
        Ok((report, skips))
    }

    fn lenient(value: serde_json::Value, skips: &mut LenientSkips) -> Option<Self> {
        let (report, inner) = Self::from_value_lenient(value).ok()?;
        skips.items += inner.items;
        Some(report)
    }
}

/// Removes `key`'s list from a JSON object so its items can be read one by
/// one. A value that is not a list stays where it is, so the strict read of
/// the object then rejects it.
fn take_items(value: &mut serde_json::Value, key: &str) -> Vec<serde_json::Value> {
    let Some(object) = value.as_object_mut() else {
        return Vec::new();
    };
    match object.remove(key) {
        Some(serde_json::Value::Array(items)) => items,
        Some(serde_json::Value::Null) | None => Vec::new(),
        Some(other) => {
            object.insert(key.to_string(), other);
            Vec::new()
        }
    }
}

/// Reads each item on its own, leaving out (and counting) those that fail.
fn decode_each<T: serde::de::DeserializeOwned>(
    items: Vec<serde_json::Value>,
    skips: &mut LenientSkips,
) -> Vec<T> {
    items
        .into_iter()
        .filter_map(|item| {
            let decoded = serde_json::from_value(item).ok();
            if decoded.is_none() {
                skips.items += 1;
            }
            decoded
        })
        .collect()
}

fn lenient_source(
    mut value: serde_json::Value,
    skips: &mut LenientSkips,
) -> Option<AccountLimitSource> {
    let accounts = take_items(&mut value, "accounts");
    let harnesses = take_items(&mut value, "harnesses");
    let Ok(mut source) = serde_json::from_value::<AccountLimitSource>(value) else {
        skips.items += 1;
        return None;
    };
    source.harnesses = decode_each(harnesses, skips);
    let listed = accounts.len();
    source.accounts = accounts
        .into_iter()
        .filter_map(|account| lenient_account(account, skips))
        .collect();
    // A credential left out here may still be on the source: no reader may
    // take its absence as a removal (the hub folding drops credentials a
    // complete listing no longer has).
    source.partial |= source.accounts.len() < listed;
    Some(source)
}

/// What an account whose every window was unreadable says instead of
/// "no limits reported", which would be untrue.
pub const UNREADABLE_WINDOWS_DETAIL: &str =
    "another computer reported these limits in a form this rein cannot read; update rein here";

fn lenient_account(mut value: serde_json::Value, skips: &mut LenientSkips) -> Option<AccountLimit> {
    let windows = take_items(&mut value, "windows");
    let last_good = take_items(&mut value, "last_good_windows");
    let also_in = take_items(&mut value, "also_in");
    let Ok(mut account) = serde_json::from_value::<AccountLimit>(value) else {
        skips.items += 1;
        return None;
    };
    let reported = windows.len() + last_good.len();
    account.windows = decode_each(windows, skips);
    account.last_good_windows = decode_each(last_good, skips);
    account.also_in = decode_each(also_in, skips);
    // Windows were reported but none could be read: that is not an empty
    // reading. It reads as a failure, so the merge prefers another
    // machine's usable reading of the same account, and a person sees why.
    if reported > 0 && account.windows.is_empty() && account.last_good_windows.is_empty() {
        account.state = AccountLimitState::Error;
        account.detail = Some(UNREADABLE_WINDOWS_DETAIL.to_owned());
        account.detail_code = None;
    }
    Some(account)
}

/// One ledger row as synced to rein-connect.
///
/// `row_id` is the idempotency key: connect stores one row per
/// `(user_id, row_id)` and ignores a retry of the same id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageSyncRow {
    /// Stable local row id.
    pub row_id: String,
    /// Thread the turn belonged to.
    pub thread_id: Option<String>,
    /// Run within the thread.
    pub run_id: Option<String>,
    /// Workspace path.
    pub workspace: Option<String>,
    /// Machine id or host label.
    pub machine: Option<String>,
    /// Account/provider label, never a secret.
    pub account: Option<String>,
    /// Harness slug.
    pub harness: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Provider that served the call.
    pub provider: Option<String>,
    /// Credential identity, when known.
    pub credential: Option<String>,
    /// Whether rein observed this or the proxy reported it.
    pub source: UsageProvenance,
    /// Proxy request id or other correlation key.
    pub correlation_id: Option<String>,
    /// Prompt tokens, including cached input.
    #[ts(type = "number")]
    pub tokens_in: u64,
    /// Completion tokens.
    #[ts(type = "number")]
    pub tokens_out: u64,
    /// Cached read input tokens.
    #[ts(type = "number")]
    pub tokens_cached_read: u64,
    /// Cached creation input tokens.
    #[ts(type = "number")]
    pub tokens_cached_creation: u64,
    /// Cost in millionths of a US dollar.
    #[ts(type = "number")]
    pub cost_micros: u64,
    /// Where the cost came from.
    pub cost_source: CostSource,
    /// Price-table version when estimated.
    pub price_table: Option<String>,
    /// Time to first token.
    #[ts(type = "number")]
    pub ttft_ms: Option<u64>,
    /// Output tokens per generation second.
    pub tps: Option<f64>,
    /// Generation time, excluding tool time.
    #[ts(type = "number")]
    pub generation_ms: u64,
    /// Wall-clock turn time.
    #[ts(type = "number")]
    pub wall_ms: u64,
    /// Turn start.
    pub started_at: DateTime<Utc>,
    /// Turn end.
    pub completed_at: DateTime<Utc>,
    /// Event timestamp used for buckets.
    pub ts: DateTime<Utc>,
    /// Raw provider payload, for reconciliation.
    pub raw: Option<serde_json::Value>,
    /// A proxy row already covered by a self-metered row.
    pub deduped: bool,
}

/// A batch of ledger rows pushed to connect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct UsageSyncRequest {
    /// Rows to store. Retrying the same batch is safe.
    pub rows: Vec<UsageSyncRow>,
}

/// Result of one idempotent sync batch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsageSyncResponse {
    /// Rows newly stored.
    #[ts(type = "number")]
    pub accepted: u64,
    /// Rows connect already had.
    #[ts(type = "number")]
    pub duplicates: u64,
}

/// Ephemeral live metering frames.
///
/// Like a proxy event these carry no durable sequence: the ledger row and the
/// durable `usage_limit_hit` event are what a reconnecting client replays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UsageStreamEvent {
    /// A running turn's counters, throttled to about one per second.
    UsageTick {
        /// Thread being metered.
        thread_id: ThreadId,
        /// Active turn within the thread, when known.
        run_id: Option<String>,
        /// Current turn counters.
        usage: Usage,
        /// Time to first token, when one has arrived.
        #[ts(type = "number | null")]
        ttft_ms: Option<u64>,
        /// Live output tokens per generation second, excluding tool time.
        tps: Option<f64>,
        /// Output tokens in `usage` counted from the streamed text because the
        /// harness has not reported them yet; 0 when every count is the
        /// harness's own. Its exact counters replace the estimate when it
        /// reports them, at the latest when the turn ends.
        #[serde(default)]
        #[ts(type = "number")]
        estimated_tokens: u64,
        /// Tokens the conversation holds now, as last reported.
        #[serde(default)]
        #[ts(type = "number | null")]
        context_tokens: Option<u64>,
        /// The model's context window, when known.
        #[serde(default)]
        #[ts(type = "number | null")]
        context_window: Option<u64>,
        /// Time since the turn started.
        #[ts(type = "number")]
        elapsed_ms: u64,
        /// Time spent in tools so far.
        #[ts(type = "number")]
        tool_ms: u64,
        /// When the tick was produced.
        at: DateTime<Utc>,
    },
    /// A limit was observed or its status changed.
    LimitStatus {
        /// The observed limit.
        status: LimitStatus,
    },
    /// An auto-resume schedule was armed, moved or cleared.
    ScheduleChanged {
        /// The schedule, or `None` when it was cleared.
        schedule: Option<ResumeSchedule>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One computer on a newer rein reports a window kind, account state,
    /// harness and source kind this build does not know. The strict read
    /// rejects connect's whole reply; the lenient one leaves out only those
    /// items, so every other computer's limits (and the known parts of the
    /// newer one's) still show.
    #[test]
    fn a_newer_computers_unknown_values_leave_the_rest_readable() {
        let reply = serde_json::json!({
            "machines": [
                {
                    "machine_id": "m-old",
                    "machine_name": "Desk",
                    "received_at": "2026-12-20T10:00:00Z",
                    "report": {"sources": [{
                        "id": "local",
                        "harnesses": ["codex"],
                        "accounts": [{"id": "codex", "harness": "codex", "windows": [
                            {"id": "five_hour", "kind": "session", "used_percent": 12.0}
                        ]}]
                    }]}
                },
                {
                    "machine_id": "m-new",
                    "machine_name": "Laptop",
                    "received_at": "2026-12-20T10:00:00Z",
                    "report": {"sources": [
                        {
                            "id": "local",
                            "harnesses": ["claude_code", "grok"],
                            "accounts": [
                                {"id": "claude_code", "harness": "claude_code", "windows": [
                                    {"id": "five_hour", "kind": "session", "used_percent": 40.0},
                                    {"id": "fortnight", "kind": "fortnight", "used_percent": 5.0}
                                ]},
                                {"id": "grok", "harness": "grok"},
                                {"id": "codex", "harness": "codex", "state": "paused"}
                            ]
                        },
                        {"id": "hub", "kind": "gateway"}
                    ]}
                },
                {
                    "machine_id": "m-broken",
                    "machine_name": "Tablet",
                    "received_at": "2026-12-20T10:00:00Z",
                    "report": {"sources": [], "remote_state": "something_new"}
                }
            ]
        });
        let bytes = serde_json::to_vec(&reply).unwrap();
        assert!(
            serde_json::from_slice::<AccountLimitsSnapshots>(&bytes).is_err(),
            "the strict read rejects every machine"
        );

        let (snapshots, skips) = AccountLimitsSnapshots::from_slice_lenient(&bytes).unwrap();
        assert_eq!(
            snapshots.machines.len(),
            2,
            "only the unreadable report is left out"
        );
        assert_eq!(skips.machines, 1);
        // `grok` in harnesses, the `grok` account, the `paused` account and
        // the `gateway` source. The `fortnight` window is kept as `other`.
        assert_eq!(skips.items, 4);

        let old = &snapshots.machines[0].report.sources[0];
        assert_eq!(old.harnesses, vec![HarnessKind::Codex]);
        assert_eq!(old.accounts[0].windows[0].used_percent, Some(12.0));
        assert!(!old.partial, "nothing was left out of this source");

        let new = &snapshots.machines[1];
        assert_eq!(new.machine_id, "m-new");
        assert_eq!(new.report.sources.len(), 1);
        let local = &new.report.sources[0];
        assert_eq!(local.harnesses, vec![HarnessKind::ClaudeCode]);
        assert_eq!(local.accounts.len(), 1);
        assert!(
            local.partial,
            "accounts were left out, so the listing is not complete"
        );
        let windows = &local.accounts[0].windows;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].kind, LimitWindowKind::Session);
        assert_eq!(windows[1].kind, LimitWindowKind::Other, "a labelled bar");
        assert_eq!(windows[1].used_percent, Some(5.0));
    }

    /// A window of a kind this build does not know reads as `other`.
    #[test]
    fn an_unknown_window_kind_reads_as_other() {
        let window: LimitWindow = serde_json::from_value(serde_json::json!(
            {"id": "fortnight", "kind": "fortnight", "label": "Fortnight", "used_percent": 5.0}
        ))
        .expect("an unknown kind still reads");
        assert_eq!(window.kind, LimitWindowKind::Other);
        assert_eq!(window.label.as_deref(), Some("Fortnight"));
        // It is written back as `other`.
        assert_eq!(
            serde_json::to_value(window.kind).unwrap(),
            serde_json::json!("other")
        );
    }

    /// Windows that were reported but none of which could be read are not
    /// an empty reading: the account reads as a failure that says why. Some
    /// unreadable windows among readable ones keep the account `ok`.
    #[test]
    fn an_account_whose_every_window_is_unreadable_is_not_empty() {
        let (report, skips) = AccountLimitsReport::from_value_lenient(serde_json::json!({
            "sources": [{"id": "local", "accounts": [
                {"id": "all", "harness": "codex", "windows": [
                    {"id": "five_hour", "kind": "session", "used_percent": "lots"}
                ]},
                {"id": "mixed", "harness": "claude_code", "windows": [
                    {"id": "five_hour", "kind": "session", "used_percent": "lots"},
                    {"id": "seven_day", "kind": "weekly", "used_percent": 20.0}
                ]},
                {"id": "empty", "harness": "opencode", "windows": []}
            ]}]
        }))
        .expect("readable");
        assert_eq!(skips.items, 2);
        let accounts = &report.sources[0].accounts;
        assert_eq!(accounts[0].state, AccountLimitState::Error);
        assert_eq!(
            accounts[0].detail.as_deref(),
            Some(UNREADABLE_WINDOWS_DETAIL)
        );
        assert_eq!(accounts[1].state, AccountLimitState::Ok);
        assert_eq!(accounts[1].windows.len(), 1);
        assert_eq!(accounts[2].state, AccountLimitState::Ok, "truly empty");
        assert!(!report.sources[0].partial, "no account was left out");
    }

    /// A reply that is not the snapshots shape at all still fails.
    #[test]
    fn a_lenient_read_still_rejects_a_reply_of_the_wrong_shape() {
        assert!(AccountLimitsSnapshots::from_slice_lenient(b"not json").is_err());
        assert!(AccountLimitsSnapshots::from_slice_lenient(br#"{"machines": 3}"#).is_err());
        let (empty, skips) = AccountLimitsSnapshots::from_slice_lenient(b"{}").unwrap();
        assert!(empty.machines.is_empty());
        assert!(skips.is_empty());
    }

    #[test]
    fn account_limits_read_from_an_older_or_newer_peer() {
        // Every field defaults, so a daemon that adds one (or a client that
        // drops one) still reads the rest.
        let report: AccountLimitsReport =
            serde_json::from_str(r#"{"sources":[{"id":"local","accounts":[{"id":"codex"}]}]}"#)
                .expect("report");
        let source = &report.sources[0];
        assert_eq!(source.kind, AccountLimitSourceKind::Local);
        assert_eq!(source.state, AccountLimitSourceState::Ok);
        assert_eq!(source.accounts[0].state, AccountLimitState::Ok);
        assert!(source.accounts[0].windows.is_empty());

        let window: LimitWindow =
            serde_json::from_str(r#"{"id":"five_hour","kind":"session","used_percent":12.5}"#)
                .expect("window");
        assert_eq!(window.kind, LimitWindowKind::Session);
        assert_eq!(window.used_percent, Some(12.5));
        assert!(!window.observed);
    }

    #[test]
    fn account_limit_states_are_snake_case_on_the_wire() {
        let value = serde_json::to_value(AccountLimitSourceState::ManagementKeyRejected)
            .expect("serialize");
        assert_eq!(value, "management_key_rejected");
        let value = serde_json::to_value(AccountLimitState::NoPlanLimits).expect("serialize");
        assert_eq!(value, "no_plan_limits");
    }

    #[test]
    fn round_two_fields_default_for_an_older_peer() {
        let report: AccountLimitsReport = serde_json::from_str(
            r#"{"sources":[{"id":"home","kind":"proxy","accounts":[{"id":"1"}]}]}"#,
        )
        .expect("report");
        assert_eq!(report.remote_state, None);
        let source = &report.sources[0];
        assert_eq!(source.machine, None);
        assert_eq!(source.hub, None);
        assert!(!source.stale);
        let account = &source.accounts[0];
        assert_eq!(account.identity, None);
        assert_eq!(account.detail_code, None);
        assert!(account.machines.is_empty() && account.also_in.is_empty());
    }

    #[test]
    fn an_unknown_detail_code_still_reads() {
        let account: AccountLimit =
            serde_json::from_str(r#"{"id":"x","detail_code":"brand_new"}"#).expect("account");
        assert_eq!(account.detail_code, Some(AccountLimitDetailCode::Unknown));
        let value = serde_json::to_value(AccountLimitDetailCode::SignInExpired).expect("serialize");
        assert_eq!(value, "sign_in_expired");
    }

    #[test]
    fn the_refresh_interval_defaults_to_five_minutes() {
        let settings: AccountLimitsSettings = serde_json::from_str("{}").expect("settings");
        assert_eq!(
            settings.refresh_interval,
            AccountLimitsInterval::FiveMinutes
        );
        assert_eq!(
            AccountLimitsInterval::FifteenMinutes.period(),
            Some(std::time::Duration::from_secs(900))
        );
        assert_eq!(AccountLimitsInterval::Off.period(), None);
        let value = serde_json::to_value(AccountLimitsInterval::OneMinute).expect("serialize");
        assert_eq!(value, "one_minute");
    }

    #[test]
    fn account_limit_settings_are_read_with_view_and_saved_with_admin() {
        let get: crate::ClientRequest =
            serde_json::from_str(r#"{"type":"get_account_limits_settings"}"#).expect("get");
        assert_eq!(get.required_scope(), crate::connect::PairScope::View);
        let set: crate::ClientRequest = serde_json::from_str(
            r#"{"type":"set_account_limits_settings","settings":{"refresh_interval":"off"}}"#,
        )
        .expect("set");
        assert_eq!(set.required_scope(), crate::connect::PairScope::Admin);
    }

    #[test]
    fn usage_prices_and_reports_from_an_older_daemon_merge_nothing() {
        let prices: UsagePrices =
            serde_json::from_str(r#"{"overrides":{},"models":[],"editable":true}"#)
                .expect("prices");
        assert!(prices.hidden.is_empty());
        assert!(prices.merged.is_empty());
        let report: UsageReport = serde_json::from_str(
            r#"{"scope":"global","scope_id":null,"range":{"since":null,"until":null},
                "group_by":"model","bucket":null,"series_group_by":null,
                "totals":{"input_tokens":0,"output_tokens":0,"cached_input_tokens":0,
                "cached_creation_tokens":0,"cost_micros":0,"ttft_ms":0,"tps":0.0,
                "wall_ms":0,"generation_ms":0,"active_ms":0,"idle_ms":0,
                "runtime_ms":0,"turns":0},"buckets":[],"series":[],"groups":[]}"#,
        )
        .expect("report");
        assert!(report.merged.is_empty());
        // An unmerged report says nothing about merges on the wire.
        let value = serde_json::to_value(&report).expect("serialize");
        assert!(value.get("merged").is_none());
    }

    #[test]
    fn model_merges_are_saved_with_admin_and_reports_merge_only_when_asked() {
        let set: crate::ClientRequest = serde_json::from_str(
            r#"{"type":"set_usage_model_merges","changes":{"a":"group","b":null}}"#,
        )
        .expect("set");
        assert_eq!(set.required_scope(), crate::connect::PairScope::Admin);
        match set {
            crate::ClientRequest::SetUsageModelMerges { changes, seen_rows } => {
                assert_eq!(changes.get("a"), Some(&Some("group".to_owned())));
                assert_eq!(changes.get("b"), Some(&None));
                assert!(seen_rows.is_none(), "a plain change has no condition");
            }
            other => panic!("unexpected request: {other:?}"),
        }
        // A client that predates merging asks for an unmerged report.
        let get: crate::ClientRequest = serde_json::from_str(
            r#"{"type":"get_usage","scope":"global","scope_id":null,
                "range":{"since":null,"until":null},"group_by":"model","bucket":null}"#,
        )
        .expect("get");
        assert!(matches!(
            get,
            crate::ClientRequest::GetUsage {
                merge_models: false,
                ..
            }
        ));
    }

    #[test]
    fn a_plain_hide_has_no_condition_and_an_older_answer_no_mark() {
        let request: crate::ClientRequest =
            serde_json::from_str(r#"{"type":"set_hidden_usage_models","changes":{"a":true}}"#)
                .expect("request");
        match request {
            crate::ClientRequest::SetHiddenUsageModels {
                hidden_by,
                seen_rows,
                ..
            } => {
                assert!(hidden_by.is_none() && seen_rows.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
        let body: crate::ResponseBody = serde_json::from_str(
            r#"{"type":"usage_prices","prices":{"overrides":{},"models":[],"editable":true},"changed":["a"]}"#,
        )
        .expect("answer");
        assert!(matches!(
            body,
            crate::ResponseBody::UsagePrices { mark: None, .. }
        ));
    }

    #[test]
    fn a_hide_answer_from_an_older_daemon_names_no_changes() {
        let body: crate::ResponseBody = serde_json::from_str(
            r#"{"type":"usage_prices","prices":{"overrides":{},"models":[],"editable":true}}"#,
        )
        .expect("answer");
        assert!(matches!(
            body,
            crate::ResponseBody::UsagePrices { changed: None, .. }
        ));
    }

    #[test]
    fn get_account_limits_defaults_to_the_cache() {
        let request: crate::ClientRequest =
            serde_json::from_str(r#"{"type":"get_account_limits"}"#).expect("request");
        assert!(matches!(
            request,
            crate::ClientRequest::GetAccountLimits { refresh: false }
        ));
        assert_eq!(request.required_scope(), crate::connect::PairScope::View);
    }
}
