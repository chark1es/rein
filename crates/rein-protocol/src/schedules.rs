//! Scheduled tasks and webhook automations.
//!
//! A scheduled task runs a prompt on the daemon without a client attached. It
//! can run on a calendar schedule (once, every N minutes or hours, daily,
//! weekly, or a five-field cron expression) or whenever its webhook URL is
//! called. The daemon owns the timer and the journal; these types are the wire
//! contract the Settings editor reads and writes.

use crate::ts::TS;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{HarnessKind, RuntimeMode};
use crate::ids::{HostId, ScheduleTaskId, ThreadId};

/// The most placeholders one webhook prompt may carry.
///
/// A prompt is rendered once per delivery; bounding the work keeps a hostile
/// template from turning one small request into an expensive scan.
pub const MAX_WEBHOOK_PLACEHOLDERS: usize = 64;

/// The largest request body a webhook accepts, in bytes.
pub const MAX_WEBHOOK_BODY_BYTES: usize = 64 * 1024;

/// Webhook deliveries accepted for one task in a rolling minute.
pub const WEBHOOK_RATE_LIMIT_PER_MINUTE: u32 = 30;

/// The most filters one webhook task may carry.
pub const MAX_WEBHOOK_FILTERS: usize = 16;

/// The longest filter path, in characters.
pub const MAX_WEBHOOK_FILTER_PATH_CHARS: usize = 200;

/// The longest text a filter compares with, in characters.
pub const MAX_WEBHOOK_FILTER_VALUE_CHARS: usize = 500;

/// How a webhook filter tests its value (ADR-268).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WebhookFilterOp {
    /// The value is exactly this text.
    Equals,
    /// The delivery has the value, and it is not this text.
    NotEquals,
    /// The text contains this text, or the list has it as an entry.
    Contains,
    /// The delivery has the value, whatever it is.
    Exists,
}

/// One test a webhook delivery must pass to start a run (ADR-268).
///
/// A value the delivery lacks passes no test. Numbers and booleans compare as
/// their JSON text; an object passes only [`WebhookFilterOp::Exists`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WebhookFilter {
    /// The value to test, named like a prompt placeholder without its braces:
    /// `body.action`, `headers.x-github-event` or `query.ref`.
    pub path: String,
    /// The test.
    pub op: WebhookFilterOp,
    /// The text to compare with; [`WebhookFilterOp::Exists`] ignores it.
    #[serde(default)]
    pub value: String,
}

/// The deliveries a task's filters ignored, since the daemon started or the
/// filters changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WebhookFiltered {
    /// How many.
    #[ts(type = "number")]
    pub count: u64,
    /// When the newest one arrived.
    pub last_at: DateTime<Utc>,
    /// The path of the filter the newest one did not match.
    pub path: String,
}

/// A task's unit for an interval schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum IntervalUnit {
    /// Minutes between runs.
    Minutes,
    /// Hours between runs.
    Hours,
}

impl IntervalUnit {
    /// The unit in words for the schedule summary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Hours => "hours",
        }
    }
}

/// When a task runs.
///
/// Times are wall-clock values in the task's time zone, except [`Self::Every`]
/// which is anchored at the task's creation. An empty webhook path is what
/// `Webhook` means; the daemon generates and stores the secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// Run once at a local date and time.
    Once {
        /// Local calendar date (`YYYY-MM-DD`).
        date: String,
        /// Local wall-clock time (`HH:MM`).
        time: String,
    },
    /// Run every `count` minutes or hours, anchored at creation.
    Every {
        /// How many units between runs; at least one.
        #[ts(type = "number")]
        count: u32,
        /// The unit.
        unit: IntervalUnit,
    },
    /// Run every day at a local wall-clock time.
    Daily {
        /// Local wall-clock time (`HH:MM`).
        time: String,
    },
    /// Run on selected weekdays at a local wall-clock time.
    Weekly {
        /// ISO weekdays, Monday = 1 through Sunday = 7.
        days: Vec<u8>,
        /// Local wall-clock time (`HH:MM`).
        time: String,
    },
    /// Run on a five-field cron expression (`minute hour day-of-month month
    /// day-of-week`), evaluated in the task's time zone.
    Cron {
        /// The five fields, whitespace separated.
        expression: String,
    },
    /// Run when the task's webhook URL receives a POST.
    Webhook,
}

impl ScheduleSpec {
    /// Whether this schedule is driven by HTTP rather than the clock.
    pub fn is_webhook(&self) -> bool {
        matches!(self, Self::Webhook)
    }

    /// The identity of this schedule's one slot, when it is a once schedule.
    ///
    /// A once task has exactly one slot, so the slot is identified by its local
    /// date and time and the zone that gives them their instant. Both
    /// occurrences of a repeated fall-back hour share that identity, while
    /// naming a different date, time or zone in an edit names a new slot.
    pub fn once_slot(&self, timezone: &str) -> Option<String> {
        match self {
            Self::Once { date, time } => Some(format!("{date}T{time}@{timezone}")),
            _ => None,
        }
    }

    /// The identity an earlier daemon stored for this once slot.
    ///
    /// Older rows name only the local date and time, so the zone was not part
    /// of the identity. A stored marker in this form is migrated to
    /// [`Self::once_slot`] when the daemon opens the task.
    pub fn legacy_once_slot(&self) -> Option<String> {
        match self {
            Self::Once { date, time } => Some(format!("{date}T{time}")),
            _ => None,
        }
    }
}

/// Where a run's prompt goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleDestination {
    /// Start a new thread for every run.
    #[default]
    NewThread,
    /// Keep one thread and continue its conversation.
    ContinueThread,
    /// Keep one thread, but start a fresh harness session for every run.
    FreshSession,
}

/// What happened to one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunOutcome {
    /// The thread was started or the message was accepted.
    Started,
    /// The previous run was still working or waiting, or the thread was
    /// paused, so this slot was skipped.
    Skipped,
    /// The run could not start; `detail` says why.
    Failed,
}

/// One entry of a task's bounded run history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct ScheduleRun {
    /// Durable run sequence, unique across tasks.
    #[ts(type = "number")]
    pub run_id: u64,
    /// The task that ran.
    pub task_id: ScheduleTaskId,
    /// The slot this run was due for; absent for a manual run or a webhook.
    pub scheduled_for: Option<DateTime<Utc>>,
    /// When the daemon handled the run.
    pub started_at: DateTime<Utc>,
    /// The thread the run started or continued, when it did.
    pub thread_id: Option<ThreadId>,
    /// The outcome.
    pub outcome: ScheduleRunOutcome,
    /// Failure text, the reason a slot was skipped, or that a started run
    /// waits in its thread's queue.
    pub detail: Option<String>,
}

/// The editable half of a task: everything a create or update request carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct ScheduleDraft {
    /// Human name shown in the list.
    pub name: String,
    /// Host that runs the task. Only this daemon's host is supported.
    pub host: HostId,
    /// Absolute workspace path on the host.
    pub workspace_path: String,
    /// Harness adapter.
    pub harness: HarnessKind,
    /// Configured ACP agent instance when `harness` is [`HarnessKind::Acp`].
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Model slug.
    pub model: String,
    /// Reasoning effort for every run. An empty value means none chosen: a
    /// thread the task continues keeps its own, and a new one runs the
    /// harness's default. Absent (an older client) keeps what an edited task
    /// has while its harness and model stay the same.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    /// Whether every run asks for the harness's fast tier. Absent keeps what
    /// an edited task has, as for `reasoning_effort`; none chosen leaves a
    /// continued thread as it is.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub fast: Option<bool>,
    /// Permission autonomy for every thread the task starts.
    pub runtime_mode: RuntimeMode,
    /// The prompt sent on every run.
    pub prompt: String,
    /// When the task runs.
    pub schedule: ScheduleSpec,
    /// Which webhook deliveries start a run: those every filter matches
    /// (ADR-268). Absent (an older client) keeps an edited webhook task's
    /// filters; an empty list clears them. Needs `hello.schedule_filters`: an
    /// older daemon would ignore them and run for every delivery.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub webhook_filters: Option<Vec<WebhookFilter>>,
    /// IANA time zone name, such as `Europe/Berlin`.
    ///
    /// An empty value means the daemon's own zone, read from `TZ` or the
    /// system, so a client that does not know the daemon's zone can omit it.
    #[serde(default)]
    pub timezone: String,
    /// Where runs go.
    pub destination: ScheduleDestination,
    /// Whether the clock or webhook may start it.
    pub enabled: bool,
}

/// One stored task as the Settings list reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct ScheduleTask {
    /// Stable task id.
    pub task_id: ScheduleTaskId,
    /// Human name.
    pub name: String,
    /// Host that runs the task.
    pub host: HostId,
    /// Absolute workspace path.
    pub workspace_path: String,
    /// Harness adapter.
    pub harness: HarnessKind,
    /// Configured ACP agent instance, when any.
    pub agent_id: Option<String>,
    /// Model slug.
    pub model: String,
    /// Reasoning effort for every run, when the task names one. A daemon from
    /// before it could be chosen does not send the field at all.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    /// Whether every run asks for the harness's fast tier, when the task says.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub fast: Option<bool>,
    /// Permission autonomy.
    pub runtime_mode: RuntimeMode,
    /// The prompt sent on every run.
    pub prompt: String,
    /// When the task runs.
    pub schedule: ScheduleSpec,
    /// Which webhook deliveries start a run; empty for every one. A daemon
    /// from before filters does not send the field at all.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub webhook_filters: Option<Vec<WebhookFilter>>,
    /// The deliveries the filters ignored, when there were any. Not announced
    /// as they arrive: it is as fresh as the last read or change of the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub webhook_filtered: Option<WebhookFiltered>,
    /// IANA time zone name.
    pub timezone: String,
    /// Where runs go.
    pub destination: ScheduleDestination,
    /// Whether the clock or webhook may start it.
    pub enabled: bool,
    /// The one thread a continuing destination uses, once its first run exists.
    pub thread_id: Option<ThreadId>,
    /// Whether a webhook URL exists for this task.
    ///
    /// The path itself is a secret. It is never part of a listed task or a
    /// change event; an admin reads it with
    /// [`crate::ClientRequest::GetScheduleWebhookUrl`] and rotating it
    /// invalidates every earlier URL.
    pub webhook_path_set: bool,
    /// The daemon path a webhook posts to, when this is a webhook task.
    ///
    /// This is the secret, so it never travels in a task body. The daemon
    /// keeps it for routing and journal columns; the wire carries only
    /// [`Self::webhook_path_set`].
    #[serde(skip)]
    #[ts(skip)]
    pub webhook_path: Option<String>,
    /// Whether a once schedule has already used its single slot.
    ///
    /// A completed once task stays spent across edits and a pause/resume, so
    /// a repeated fall-back hour cannot run it a second time.
    #[serde(default)]
    pub once_consumed: bool,
    /// The spent Once slot's identity (its local date and time, and its zone).
    ///
    /// The marker belongs to the slot, not a bare flag: it is persisted when
    /// the slot is admitted, so pausing during the run and resuming cannot arm
    /// the same slot again, while naming a different date, time or zone in an
    /// edit arms a new one. Both occurrences of a repeated fall-back hour are
    /// the same slot. This is daemon state and never part of a task body.
    #[serde(skip)]
    #[ts(skip)]
    pub once_consumed_slot: Option<String>,
    /// Original due time and failed starts of an unaccepted Once prompt.
    /// A pause hides the clock but does not lose a returned slot.
    #[serde(skip)]
    #[ts(skip)]
    pub once_retry: Option<(DateTime<Utc>, u32)>,
    /// Earliest automatic retry of that slot, independent of its due time.
    #[serde(skip)]
    #[ts(skip)]
    pub once_retry_at: Option<DateTime<Utc>>,
    /// The next clock run, in UTC. Absent for webhook tasks, a spent once
    /// task, and a disabled task.
    pub next_run_at: Option<DateTime<Utc>>,
    /// The most recent run, when one was recorded.
    pub last_run: Option<ScheduleRun>,
    /// When the task was created.
    pub created_at: DateTime<Utc>,
    /// When the task was last edited.
    pub updated_at: DateTime<Utc>,
}

impl ScheduleTask {
    /// The editable fields of this task.
    pub fn draft(&self) -> ScheduleDraft {
        ScheduleDraft {
            name: self.name.clone(),
            host: self.host.clone(),
            workspace_path: self.workspace_path.clone(),
            harness: self.harness,
            agent_id: self.agent_id.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            fast: self.fast,
            runtime_mode: self.runtime_mode,
            prompt: self.prompt.clone(),
            schedule: self.schedule.clone(),
            webhook_filters: self.webhook_filters.clone(),
            timezone: self.timezone.clone(),
            destination: self.destination,
            enabled: self.enabled,
        }
    }
}

/// A change to one task's enabled state, as a transient event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleEvent {
    /// A task was created, edited, ran, or enabled/disabled.
    Upserted {
        /// The task's current state.
        task: Box<ScheduleTask>,
    },
    /// A task was deleted.
    Removed {
        /// The deleted task.
        task_id: ScheduleTaskId,
    },
}

/// Parses a local date string from a once schedule.
pub fn parse_once_date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

/// Parses a local time string from a schedule.
pub fn parse_schedule_time(value: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(value, "%H:%M").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_specs_round_trip_as_tagged_json() {
        let once = ScheduleSpec::Once {
            date: "2026-12-01".into(),
            time: "09:30".into(),
        };
        let json = serde_json::to_value(&once).expect("serialise");
        assert_eq!(json["kind"], "once");
        assert_eq!(
            serde_json::from_value::<ScheduleSpec>(json).expect("deserialise"),
            once
        );

        let cron = ScheduleSpec::Cron {
            expression: "*/5 * * * *".into(),
        };
        let json = serde_json::to_value(&cron).expect("serialise");
        assert_eq!(json["kind"], "cron");
        assert_eq!(
            serde_json::from_value::<ScheduleSpec>(json).expect("deserialise"),
            cron
        );
    }

    /// A client from before a task could name its effort sends neither field.
    #[test]
    fn a_draft_without_an_effort_or_fast_tier_still_parses() {
        let draft: ScheduleDraft = serde_json::from_value(serde_json::json!({
            "name": "Nightly review",
            "host": "host_1",
            "workspace_path": "/tmp",
            "harness": "claude_code",
            "model": "sonnet",
            "runtime_mode": "approval_required",
            "prompt": "Review the diff.",
            "schedule": {"kind": "daily", "time": "09:00"},
            "destination": "new_thread",
            "enabled": true,
        }))
        .expect("an older client's draft");
        assert_eq!(draft.reasoning_effort, None);
        assert_eq!(draft.fast, None);
        // Absent, not empty: an edit from that client keeps the filters.
        assert_eq!(draft.webhook_filters, None);
    }

    #[test]
    fn a_filter_reads_as_the_editor_writes_it() {
        let filter: WebhookFilter = serde_json::from_value(serde_json::json!({
            "path": "body.action",
            "op": "not_equals",
            "value": "labeled",
        }))
        .expect("a filter");
        assert_eq!(filter.op, WebhookFilterOp::NotEquals);
        let exists: WebhookFilter =
            serde_json::from_value(serde_json::json!({"path": "query.ref", "op": "exists"}))
                .expect("a filter with no text");
        assert_eq!(exists.value, "");
        assert!(
            serde_json::from_value::<WebhookFilter>(
                serde_json::json!({"path": "body.action", "op": "matches", "value": ".*"})
            )
            .is_err()
        );
    }

    #[test]
    fn an_unknown_schedule_kind_is_rejected() {
        let error = serde_json::from_value::<ScheduleSpec>(serde_json::json!({
            "kind": "moon_phase",
        }));
        assert!(error.is_err());
    }

    #[test]
    fn time_and_date_helpers_require_the_documented_shape() {
        assert!(parse_once_date("2026-02-30").is_none());
        assert!(parse_once_date("2026-12-01").is_some());
        assert!(parse_schedule_time("24:00").is_none());
        assert!(parse_schedule_time("09:30").is_some());
    }
}
