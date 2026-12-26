//! Workflow definition files: TOML in, a validated [`Definition`] out.
//!
//! TOML rather than YAML (ADR-152): rein already reads TOML, it has comments
//! and literal multi-line strings (`'''…'''`) that keep a shell command or a
//! prompt exactly as written, it has no indentation-sensitive structure and
//! no implicit typing (YAML's `no` → `false`), and `toml` is already a
//! workspace dependency with a maintained serde implementation.
//!
//! Every check that can be made without running anything is made here, so a
//! broken file is reported on the Workflows page before a run trips over it:
//! unknown keys, a step reading a later step's output, a placeholder in a
//! shell command, an impossible schedule.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use rein_protocol::{
    HarnessKind, IntervalUnit, RuntimeMode, ScheduleSpec, WORKFLOW_SUBJECT_MAX_CHARS,
    WORKFLOW_TAG_MAX_CHARS, WORKFLOW_TAGS_MAX, WorkflowEventKind, WorkflowPayloadField,
    WorkflowSignalField, WorkflowSignalFieldKind, WorkflowStepInfo, WorkflowStepKind,
};
use serde::Deserialize;

use super::result::ResultSchema;
use super::template::{self, Placeholder, StepField};
use super::work::Follow;

/// Largest definition file the daemon reads.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
/// Most steps one workflow may have.
pub const MAX_STEPS: usize = 50;
/// Most start-form fields.
pub const MAX_PAYLOAD_FIELDS: usize = 20;
/// Most environment variables one shell step may declare.
pub const MAX_ENV: usize = 32;
/// Highest concurrency limit.
pub const MAX_CONCURRENCY: u32 = 20;
/// Longest template (prompt, question, stdin) in bytes.
pub const MAX_TEMPLATE_BYTES: usize = 256 * 1024;
/// Default shell step time limit.
pub const DEFAULT_SHELL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Longest shell step time limit.
pub const MAX_SHELL_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
/// Default agent step time limit.
pub const DEFAULT_AGENT_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// Longest agent step time limit.
pub const MAX_AGENT_TIMEOUT: Duration = Duration::from_secs(48 * 3600);
/// How long a step with `wait_for` stays quiet before it is over, when
/// `quiet` gives no time.
pub const DEFAULT_QUIET: Duration = Duration::from_secs(10 * 60);
/// Most corrections a step with a `result` may ask for.
pub const MAX_CORRECTIONS: u32 = 5;
/// Corrections asked for when `corrections` gives no number.
pub const DEFAULT_CORRECTIONS: u32 = 2;
/// Longest sleep, and longest time limit on a question, a signal or a child
/// run.
pub const MAX_WAIT: Duration = Duration::from_secs(365 * 86_400);
/// Most fields one signal may carry.
pub const MAX_SIGNAL_FIELDS: usize = 20;
/// Most times a step may run in all under `retry`.
pub const MAX_ATTEMPTS: u32 = 10;
/// Pause before the second attempt when `retry` gives none.
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(10);
/// Longest pause between two attempts.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(24 * 3600);
/// Where a growing pause stops growing when `retry` gives no `max_delay`.
const DEFAULT_MAX_RETRY_DELAY: Duration = Duration::from_secs(3600);

/// A parsed and validated workflow.
#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    /// The file stem.
    pub name: String,
    /// The file's `version`.
    pub version: u32,
    /// Display title.
    pub title: String,
    /// Optional description.
    pub description: Option<String>,
    /// Tags every run of it carries.
    pub tags: Vec<String>,
    /// Template for what a run is about.
    pub subject: Option<String>,
    /// Active runs allowed at once.
    pub concurrency: u32,
    /// The start form.
    pub payload: Vec<WorkflowPayloadField>,
    /// What else starts it.
    pub trigger: Trigger,
    /// The steps in order.
    pub steps: Vec<Step>,
}

/// Schedule, webhook and repository triggers. A manual start is always possible.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trigger {
    /// The schedule, reusing the scheduled-task engine's shapes.
    pub schedule: Option<ScheduleSpec>,
    /// IANA zone the schedule is read in; the daemon's when absent.
    pub timezone: Option<String>,
    /// Whether the workflow has a webhook path.
    pub webhook: bool,
    /// The repository events that start it.
    pub events: Option<EventTrigger>,
}

/// `[trigger] on`: start when something is opened in a project's repository.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EventTrigger {
    /// The events, each once.
    pub kinds: Vec<WorkflowEventKind>,
    /// The folder whose repository is watched (absolute or `~/…`).
    pub project: String,
    /// The forge account's login or id, when several fit the repository.
    pub account: Option<String>,
}

/// One step.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// Unique id.
    pub id: String,
    /// The step runs only when this holds.
    pub condition: Option<Condition>,
    /// How a failure is tried again.
    pub retry: Option<RetryPolicy>,
    /// What it does.
    pub action: Action,
}

/// How the pause between attempts grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backoff {
    /// The same pause every time.
    Fixed,
    /// Twice the last pause.
    Exponential,
}

/// A step's `retry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How often the step may run in all, the first time included.
    pub attempts: u32,
    /// Pause before the second attempt.
    pub delay: Duration,
    /// How later pauses grow.
    pub backoff: Backoff,
    /// The longest pause.
    pub max_delay: Duration,
}

impl RetryPolicy {
    /// The pause after `attempt` (from 1) failed.
    pub fn pause_after(&self, attempt: u32) -> Duration {
        match self.backoff {
            Backoff::Fixed => self.delay,
            Backoff::Exponential => {
                let doublings = attempt.saturating_sub(1).min(31);
                self.delay
                    .saturating_mul(1_u32 << doublings)
                    .min(self.max_delay)
            }
        }
    }
}

/// What a step does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Start a thread and wait for its turn.
    Agent(AgentStep),
    /// Run a command.
    Shell(ShellStep),
    /// Ask the person.
    Ask(AskStep),
    /// End the run.
    Stop {
        /// Template for why.
        reason: String,
    },
    /// Run another workflow and wait for it.
    Workflow(CallStep),
    /// Wait for time to pass.
    Sleep(SleepStep),
    /// Wait for a signal.
    Signal(SignalStep),
}

/// A `workflow` step.
#[derive(Clone, Debug, PartialEq)]
pub struct CallStep {
    /// The child workflow's name.
    pub workflow: String,
    /// Templates for the child's start form.
    pub payload: BTreeMap<String, String>,
    /// How long the child may take, its time in the queue included.
    pub timeout: Option<Duration>,
}

/// A `sleep` step. Both forms are templates.
#[derive(Clone, Debug, PartialEq)]
pub enum SleepStep {
    /// `duration = "2h"`.
    For(String),
    /// `until = "2026-12-31T09:00:00Z"`.
    Until(String),
}

/// A `signal` step.
#[derive(Clone, Debug, PartialEq)]
pub struct SignalStep {
    /// The signal's name.
    pub name: String,
    /// The fields it carries, in name order.
    pub fields: Vec<WorkflowSignalField>,
    /// How long to wait for it.
    pub limit: Option<WaitLimit>,
}

/// A time limit on a question or a signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitLimit {
    /// How long to wait.
    pub timeout: Duration,
    /// Carry on past the step instead of failing the run.
    pub carry_on: bool,
}

/// An `agent` step.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentStep {
    /// Harness adapter; absent when the step continues a thread, which has
    /// its own.
    pub harness: Option<HarnessKind>,
    /// ACP agent instance when the harness is ACP.
    pub agent_id: Option<String>,
    /// Model slug; `default` is the harness's own default.
    pub model: String,
    /// Project folder (absolute or `~/…`), or a project on `machine` by its
    /// path, name or id. Empty when the step continues a thread.
    pub project: String,
    /// Prompt template.
    pub prompt: String,
    /// Permission mode for the thread, or the most a continued thread may do
    /// in this step.
    pub mode: RuntimeMode,
    /// How long the step may take, corrections and `wait_for` included.
    pub timeout: Duration,
    /// The linked computer it runs on, by name or id.
    pub machine: Option<String>,
    /// The thread it continues: an id, or an earlier step's.
    pub thread: Option<String>,
    /// What its answer must fit.
    pub result: Option<ResultSpec>,
    /// What it waits for after its turn.
    pub follow: Option<Follow>,
}

/// An agent step's `result` and `corrections`.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultSpec {
    /// The declared schema.
    pub schema: ResultSchema,
    /// How often the agent is asked to correct an answer that does not fit.
    pub corrections: u32,
}

/// Which program runs a shell step's command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    /// `sh -c`.
    Sh,
    /// `bash -c`.
    Bash,
    /// `pwsh -NoProfile -NonInteractive -Command`.
    Pwsh,
    /// Windows PowerShell, same flags.
    PowerShell,
}

impl ShellKind {
    /// The platform default: `sh` on Unix, Windows PowerShell on Windows.
    ///
    /// Never `cmd.exe`: it expands `%NAME%` before it parses the line, so a
    /// value with `&` in it would run as a second command. PowerShell's
    /// `$env:NAME` and sh's `"$NAME"` are read as data.
    pub fn platform_default() -> Self {
        if cfg!(windows) {
            Self::PowerShell
        } else {
            Self::Sh
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "sh" => Self::Sh,
            "bash" => Self::Bash,
            "pwsh" => Self::Pwsh,
            "powershell" => Self::PowerShell,
            _ => return None,
        })
    }
}

/// A `shell` step.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellStep {
    /// Working folder (absolute or `~/…`).
    pub project: String,
    /// The command, exactly as written in the file. Never a template.
    pub command: String,
    /// Which shell runs it.
    pub shell: ShellKind,
    /// Environment variables; values are templates.
    pub env: BTreeMap<String, String>,
    /// Standard input template.
    pub stdin: Option<String>,
    /// How long it may run.
    pub timeout: Duration,
    /// A non-zero exit continues the run instead of failing it.
    pub continue_on_error: bool,
}

/// An `ask` step.
#[derive(Clone, Debug, PartialEq)]
pub struct AskStep {
    /// Question template.
    pub title: String,
    /// Context template.
    pub body: Option<String>,
    /// The answers.
    pub choices: Vec<String>,
    /// How long to wait for one.
    pub limit: Option<WaitLimit>,
}

/// An `if` condition: the rendered value compared with a rendered operand.
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    /// Template for the left side.
    pub value: String,
    /// How to compare.
    pub op: ConditionOp,
    /// Template for the right side.
    pub operand: String,
}

/// A comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionOp {
    /// Equal after trimming whitespace.
    Equals,
    /// Not equal after trimming whitespace.
    NotEquals,
    /// The value contains the operand.
    Contains,
    /// The value does not contain the operand.
    NotContains,
}

impl Step {
    /// The wire kind.
    pub fn kind(&self) -> WorkflowStepKind {
        match self.action {
            Action::Agent(_) => WorkflowStepKind::Agent,
            Action::Shell(_) => WorkflowStepKind::Shell,
            Action::Ask(_) => WorkflowStepKind::Ask,
            Action::Stop { .. } => WorkflowStepKind::Stop,
            Action::Workflow(_) => WorkflowStepKind::Workflow,
            Action::Sleep(_) => WorkflowStepKind::Sleep,
            Action::Signal(_) => WorkflowStepKind::Signal,
        }
    }

    /// A one-line description for lists.
    pub fn summary(&self) -> String {
        fn first_line(text: &str) -> String {
            let line = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("");
            let line = line.trim();
            if line.chars().count() > 80 {
                format!("{}…", line.chars().take(79).collect::<String>())
            } else {
                line.to_owned()
            }
        }
        match &self.action {
            Action::Agent(agent) => {
                let mut who = serde_json::to_value(agent.harness)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "thread".to_owned());
                if let Some(machine) = &agent.machine {
                    who = format!("{who} @ {machine}");
                }
                format!("{who} · {}", first_line(&agent.prompt))
            }
            Action::Shell(shell) => first_line(&shell.command),
            Action::Ask(ask) => first_line(&ask.title),
            Action::Stop { reason } => first_line(reason),
            Action::Workflow(call) => call.workflow.clone(),
            Action::Sleep(SleepStep::For(text) | SleepStep::Until(text)) => first_line(text),
            Action::Signal(signal) => signal.name.clone(),
        }
    }

    /// The wire view.
    pub fn info(&self) -> WorkflowStepInfo {
        WorkflowStepInfo {
            id: self.id.clone(),
            kind: self.kind(),
            summary: self.summary(),
            conditional: self.condition.is_some(),
            attempts: self.retry.as_ref().map(|retry| retry.attempts),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefinition {
    version: i64,
    title: Option<String>,
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    subject: Option<String>,
    concurrency: Option<i64>,
    #[serde(default)]
    payload: Vec<RawField>,
    trigger: Option<RawTrigger>,
    #[serde(default)]
    steps: Vec<RawStep>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawField {
    name: String,
    label: Option<String>,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    multiline: bool,
    default: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrigger {
    cron: Option<String>,
    every: Option<String>,
    daily: Option<String>,
    timezone: Option<String>,
    #[serde(default)]
    webhook: bool,
    on: Option<Vec<String>>,
    project: Option<String>,
    account: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    id: Option<String>,
    kind: String,
    #[serde(rename = "if")]
    condition: Option<RawCondition>,
    // agent
    harness: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    prompt: Option<String>,
    mode: Option<String>,
    machine: Option<String>,
    thread: Option<String>,
    result: Option<toml::Value>,
    corrections: Option<i64>,
    wait_for: Option<Vec<String>>,
    quiet: Option<String>,
    // agent and shell
    project: Option<String>,
    timeout: Option<String>,
    // shell
    command: Option<String>,
    shell: Option<String>,
    env: Option<BTreeMap<String, String>>,
    stdin: Option<String>,
    continue_on_error: Option<bool>,
    // ask
    title: Option<String>,
    body: Option<String>,
    choices: Option<Vec<String>>,
    // stop
    reason: Option<String>,
    // workflow
    workflow: Option<String>,
    payload: Option<BTreeMap<String, String>>,
    // sleep
    duration: Option<String>,
    until: Option<String>,
    // signal
    signal: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    // ask and signal
    on_timeout: Option<String>,
    // agent, shell and workflow
    retry: Option<RawRetry>,
}

impl RawStep {
    /// The kind-specific keys the file sets.
    fn keys(&self) -> Vec<&'static str> {
        [
            ("harness", self.harness.is_some()),
            ("agent", self.agent.is_some()),
            ("model", self.model.is_some()),
            ("prompt", self.prompt.is_some()),
            ("mode", self.mode.is_some()),
            ("machine", self.machine.is_some()),
            ("thread", self.thread.is_some()),
            ("result", self.result.is_some()),
            ("corrections", self.corrections.is_some()),
            ("wait_for", self.wait_for.is_some()),
            ("quiet", self.quiet.is_some()),
            ("project", self.project.is_some()),
            ("timeout", self.timeout.is_some()),
            ("command", self.command.is_some()),
            ("shell", self.shell.is_some()),
            ("env", self.env.is_some()),
            ("stdin", self.stdin.is_some()),
            ("continue_on_error", self.continue_on_error.is_some()),
            ("title", self.title.is_some()),
            ("body", self.body.is_some()),
            ("choices", self.choices.is_some()),
            ("reason", self.reason.is_some()),
            ("workflow", self.workflow.is_some()),
            ("payload", self.payload.is_some()),
            ("duration", self.duration.is_some()),
            ("until", self.until.is_some()),
            ("signal", self.signal.is_some()),
            ("fields", self.fields.is_some()),
            ("on_timeout", self.on_timeout.is_some()),
            ("retry", self.retry.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRetry {
    attempts: i64,
    delay: Option<String>,
    backoff: Option<String>,
    max_delay: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCondition {
    value: String,
    equals: Option<String>,
    not_equals: Option<String>,
    contains: Option<String>,
    not_contains: Option<String>,
}

/// Whether `name` can name a workflow file (`<name>.toml`).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_step_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_env_name(name: &str) -> bool {
    valid_field_name(name) && !name.to_ascii_uppercase().starts_with("REIN_")
}

/// Whether `name` can name a signal.
pub fn valid_signal_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Checks run tags and drops repeats, keeping the first order.
pub fn check_tags(tags: Vec<String>) -> Result<Vec<String>, String> {
    if tags.len() > WORKFLOW_TAGS_MAX {
        return Err(format!("at most {WORKFLOW_TAGS_MAX} tags are allowed."));
    }
    let mut out: Vec<String> = Vec::with_capacity(tags.len());
    for tag in tags {
        let valid = !tag.is_empty()
            && tag.chars().count() <= WORKFLOW_TAG_MAX_CHARS
            && tag.chars().all(|c| {
                c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '@' | '#' | '+')
            });
        if !valid {
            return Err(format!(
                "the tag `{tag}` must be 1 to {WORKFLOW_TAG_MAX_CHARS} letters, digits or - _ . : / @ # +, without spaces."
            ));
        }
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    Ok(out)
}

/// A rendered subject on one line, cut to its limit; `None` when nothing is
/// left. A webhook's text can end up here, so it never fails a run.
pub fn tidy_subject(text: &str) -> Option<String> {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let subject: String = line
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(WORKFLOW_SUBJECT_MAX_CHARS)
        .collect();
    let subject = subject.trim_end();
    (!subject.is_empty()).then(|| subject.to_owned())
}

/// Variables that change what runs, or how a shell or interpreter starts,
/// before the fixed command reads its data. A file may set them to a fixed
/// value; a `{{…}}` value (a payload or a step's output) is refused.
const STARTUP_ENV: &[&str] = &[
    "BASH_ENV",
    "BASHOPTS",
    "CDPATH",
    "COMSPEC",
    "ENV",
    "GLOBIGNORE",
    "HOME",
    "IFS",
    "JAVA_TOOL_OPTIONS",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PATH",
    "PATHEXT",
    "PERL5LIB",
    "PERL5OPT",
    "PERLLIB",
    "PROMPT_COMMAND",
    "PS4",
    "PSMODULEPATH",
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "RUBYLIB",
    "RUBYOPT",
    "SHELLOPTS",
    "ZDOTDIR",
    "_JAVA_OPTIONS",
];

/// Prefixes of the same kind: the dynamic loaders, exported bash functions
/// and git's command hooks (`GIT_SSH_COMMAND`, `GIT_CONFIG_*`).
const STARTUP_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "BASH_FUNC_", "GIT_"];

/// Whether `name` controls program lookup or interpreter startup. Compared
/// without case, since Windows treats `Path` and `PATH` as one variable.
fn startup_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    STARTUP_ENV.contains(&upper.as_str())
        || STARTUP_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// Parses `30s`, `10m`, `6h` or `2d`.
pub fn parse_duration(value: &str) -> Option<Duration> {
    let value = value.trim();
    let (digits, unit) = value.split_at(value.find(|c: char| !c.is_ascii_digit())?);
    let count: u64 = digits.parse().ok().filter(|count| *count > 0)?;
    let seconds = match unit {
        "s" => count,
        "m" => count.checked_mul(60)?,
        "h" => count.checked_mul(3600)?,
        "d" => count.checked_mul(86_400)?,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

fn enum_from_str<T: serde::de::DeserializeOwned>(value: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

/// Parses and validates one file. `name` is the file stem.
pub fn parse(name: &str, source: &str) -> Result<Definition, String> {
    if !valid_name(name) {
        return Err(
            "The file name must start with a letter or digit and use only letters, digits, - and _ (at most 64)."
                .into(),
        );
    }
    if source.len() > MAX_FILE_BYTES {
        return Err(format!(
            "The file is larger than {} KiB.",
            MAX_FILE_BYTES / 1024
        ));
    }
    let raw: RawDefinition =
        toml::from_str(source).map_err(|error| describe_toml_error(source, &error))?;
    let version = u32::try_from(raw.version)
        .ok()
        .filter(|version| *version >= 1)
        .ok_or("`version` must be a whole number of 1 or more.")?;
    let title = raw
        .title
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| name.to_owned());
    if title.chars().count() > 120 {
        return Err("`title` is longer than 120 characters.".into());
    }
    let concurrency = match raw.concurrency {
        None => 1,
        Some(value) => u32::try_from(value)
            .ok()
            .filter(|value| (1..=MAX_CONCURRENCY).contains(value))
            .ok_or_else(|| format!("`concurrency` must be between 1 and {MAX_CONCURRENCY}."))?,
    };

    if raw.payload.len() > MAX_PAYLOAD_FIELDS {
        return Err(format!(
            "A workflow may have at most {MAX_PAYLOAD_FIELDS} payload fields."
        ));
    }
    let mut field_names = HashSet::new();
    let mut payload = Vec::new();
    for field in raw.payload {
        if !valid_field_name(&field.name) {
            return Err(format!(
                "Payload field `{}`: a name starts with a letter or _ and uses only letters, digits and _.",
                field.name
            ));
        }
        if !field_names.insert(field.name.clone()) {
            return Err(format!("Payload field `{}` is listed twice.", field.name));
        }
        payload.push(WorkflowPayloadField {
            label: field
                .label
                .map(|label| label.trim().to_owned())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| field.name.clone()),
            name: field.name,
            required: field.required,
            multiline: field.multiline,
            default: field.default,
        });
    }

    let trigger = parse_trigger(raw.trigger)?;
    if trigger.schedule.is_some()
        && let Some(field) = payload
            .iter()
            .find(|field| field.required && field.default.is_none())
    {
        return Err(format!(
            "Payload field `{}` is required but has no `default`, so a scheduled run could not start. Give it a default.",
            field.name
        ));
    }

    if trigger.events.is_some() {
        if let Some(field) = payload
            .iter()
            .find(|field| field.required && field.default.is_none())
        {
            return Err(format!(
                "Payload field `{}` is required but has no `default`, so a run started by `[trigger] on` could not start. Give it a default.",
                field.name
            ));
        }
        // What was opened arrives as `payload.event`.
        if !field_names.insert("event".to_owned()) {
            return Err(
                "Payload field `event`: `[trigger] on` fills in `payload.event` itself. Use another name."
                    .into(),
            );
        }
    }

    if raw.steps.is_empty() {
        return Err("A workflow needs at least one `[[steps]]` entry.".into());
    }
    if raw.steps.len() > MAX_STEPS {
        return Err(format!("A workflow may have at most {MAX_STEPS} steps."));
    }
    let tags = check_tags(raw.tags).map_err(|error| format!("`tags`: {error}"))?;
    let mut scope = Scope {
        workflow: name.to_owned(),
        fields: field_names,
        webhook: trigger.webhook,
        signals: HashMap::new(),
        threads: HashSet::new(),
    };
    let subject = raw.subject.filter(|subject| !subject.trim().is_empty());
    if let Some(subject) = &subject {
        check_template(subject, "subject", &scope, &[])?;
    }
    let mut earlier: Vec<String> = Vec::new();
    let mut steps = Vec::new();
    for (index, raw_step) in raw.steps.into_iter().enumerate() {
        let id = raw_step
            .id
            .clone()
            .unwrap_or_else(|| format!("step-{}", index + 1));
        if !valid_step_id(&id) {
            return Err(format!(
                "Step {}: an id uses only letters, digits, - and _ (at most 64).",
                index + 1
            ));
        }
        if earlier.contains(&id) {
            return Err(format!("Step id `{id}` is used twice."));
        }
        let step = parse_step(&id, raw_step, &scope, &earlier)
            .map_err(|message| format!("Step `{id}`: {message}"))?;
        if let Action::Signal(signal) = &step.action {
            // A signal is checked when it arrives, which can be before its
            // step is reached, so its name must mean one set of fields.
            let differs = steps.iter().any(|earlier: &Step| {
                matches!(&earlier.action, Action::Signal(other)
                    if other.name == signal.name && other.fields != signal.fields)
            });
            if differs {
                return Err(format!(
                    "Step `{id}`: an earlier step waits for the signal `{}` with other `fields`. Use the same fields or another name.",
                    signal.name
                ));
            }
            scope.signals.insert(id.clone(), signal.fields.clone());
        }
        if let Action::Agent(agent) = &step.action {
            if let Some(result) = &agent.result {
                scope.signals.insert(id.clone(), result.schema.fields());
            }
            if agent.machine.is_none() {
                scope.threads.insert(id.clone());
            }
        }
        earlier.push(id);
        steps.push(step);
    }

    Ok(Definition {
        name: name.to_owned(),
        version,
        title,
        description: raw
            .description
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()),
        tags,
        subject,
        concurrency,
        payload,
        trigger,
        steps,
    })
}

/// A TOML error in one line, with its line number.
fn describe_toml_error(source: &str, error: &toml::de::Error) -> String {
    let message = error.message().trim_end_matches('\n');
    match error.span() {
        Some(span) => {
            let line = source[..span.start.min(source.len())].matches('\n').count() + 1;
            format!("Line {line}: {message}")
        }
        None => message.to_owned(),
    }
}

fn parse_trigger(raw: Option<RawTrigger>) -> Result<Trigger, String> {
    let Some(raw) = raw else {
        return Ok(Trigger::default());
    };
    let named = [raw.cron.is_some(), raw.every.is_some(), raw.daily.is_some()]
        .into_iter()
        .filter(|set| *set)
        .count();
    if named > 1 {
        return Err("`[trigger]` takes one of `cron`, `every` or `daily`, not several.".into());
    }
    let schedule = if let Some(expression) = raw.cron {
        crate::schedules::CronExpr::parse(&expression)
            .map_err(|error| format!("`[trigger] cron`: {error}"))?;
        Some(ScheduleSpec::Cron { expression })
    } else if let Some(every) = raw.every {
        let duration = parse_duration(&every)
            .filter(|duration| duration.as_secs() >= 60 && duration.as_secs() % 60 == 0)
            .ok_or(
                "`[trigger] every` must be whole minutes or hours, such as \"30m\" or \"6h\".",
            )?;
        let minutes = duration.as_secs() / 60;
        let spec = if minutes % 60 == 0 {
            ScheduleSpec::Every {
                count: u32::try_from(minutes / 60).map_err(|_| "`every` is too long.")?,
                unit: IntervalUnit::Hours,
            }
        } else {
            ScheduleSpec::Every {
                count: u32::try_from(minutes).map_err(|_| "`every` is too long.")?,
                unit: IntervalUnit::Minutes,
            }
        };
        if minutes > crate::schedules::MAX_INTERVAL_MINUTES {
            return Err("`[trigger] every` is longer than the scheduler allows.".into());
        }
        Some(spec)
    } else if let Some(time) = raw.daily {
        let spec = ScheduleSpec::Daily { time };
        crate::schedules::next_after(
            &spec,
            chrono_tz::UTC,
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
        .map_err(|error| format!("`[trigger] daily`: {error}"))?;
        Some(spec)
    } else {
        None
    };
    let zone = match &raw.timezone {
        Some(zone) => {
            if schedule.is_none() {
                return Err("`[trigger] timezone` only applies with a schedule.".into());
            }
            crate::schedules::parse_timezone(zone)
                .map_err(|error| format!("`[trigger] timezone`: {error}"))?
        }
        None => crate::schedules::daemon_timezone().0,
    };
    if let Some(spec) = &schedule {
        // A schedule that parses can still never come round (`0 0 31 2 *`).
        // Find its next slot in the zone it runs in, as the runner will.
        let now = chrono::Utc::now();
        match crate::schedules::next_after(spec, zone, now, now) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err("`[trigger]`: this schedule never comes round again.".into());
            }
            Err(error) => return Err(format!("`[trigger]`: {error}")),
        }
    }
    Ok(Trigger {
        schedule,
        timezone: raw.timezone,
        webhook: raw.webhook,
        events: parse_events(raw.on, raw.project, raw.account)?,
    })
}

fn parse_events(
    on: Option<Vec<String>>,
    project: Option<String>,
    account: Option<String>,
) -> Result<Option<EventTrigger>, String> {
    let Some(on) = on else {
        let stray = [
            ("project", project.is_some()),
            ("account", account.is_some()),
        ]
        .into_iter()
        .find_map(|(key, set)| set.then_some(key));
        return match stray {
            Some(key) => Err(format!("`[trigger] {key}` only applies with `on`.")),
            None => Ok(None),
        };
    };
    let mut kinds = Vec::new();
    for name in on {
        let kind = WorkflowEventKind::parse(&name).ok_or_else(|| {
            format!("`[trigger] on`: \"{name}\" must be issue_opened or pull_request_opened.")
        })?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if kinds.is_empty() {
        return Err("`[trigger] on` needs issue_opened, pull_request_opened or both.".into());
    }
    let project = project
        .filter(|project| !project.trim().is_empty())
        .ok_or("`[trigger] on` needs `project`, the folder whose repository to watch.")?;
    check_folder(&project).map_err(|error| format!("`[trigger]`: {error}"))?;
    Ok(Some(EventTrigger {
        kinds,
        project,
        account: account
            .map(|account| account.trim().to_owned())
            .filter(|account| !account.is_empty()),
    }))
}

/// What templates may name.
struct Scope {
    /// The workflow's own name.
    workflow: String,
    fields: HashSet<String>,
    webhook: bool,
    /// The fields of each earlier `signal` step, and of each earlier `agent`
    /// step's `result`, by step id.
    signals: HashMap<String, Vec<WorkflowSignalField>>,
    /// The earlier `agent` steps whose thread is on this computer.
    threads: HashSet<String>,
}

/// Checks every placeholder in `text` against the payload and the steps
/// before this one.
fn check_template(text: &str, what: &str, scope: &Scope, earlier: &[String]) -> Result<(), String> {
    if text.len() > MAX_TEMPLATE_BYTES {
        return Err(format!(
            "`{what}` is larger than {} KiB.",
            MAX_TEMPLATE_BYTES / 1024
        ));
    }
    for placeholder in template::placeholders(text).map_err(|error| format!("`{what}`: {error}"))? {
        match placeholder {
            Placeholder::Payload(path) => {
                let root = path.split('.').next().unwrap_or("");
                let webhook_root = matches!(root, "body" | "headers" | "query");
                if !(scope.fields.contains(root) || (scope.webhook && webhook_root)) {
                    return Err(format!(
                        "`{what}` names `payload.{path}`, but there is no payload field `{root}`{}.",
                        if scope.webhook {
                            " (a webhook run also has `payload.body`, `payload.headers` and `payload.query`)"
                        } else {
                            ""
                        }
                    ));
                }
            }
            Placeholder::Step { id, .. } => {
                if !earlier.iter().any(|earlier| earlier == &id) {
                    return Err(format!(
                        "`{what}` names `steps.{id}`, which is not an earlier step."
                    ));
                }
            }
            Placeholder::Signal { id, path } => {
                let root = path.split('.').next().unwrap_or("");
                let Some(fields) = scope.signals.get(&id) else {
                    return Err(format!(
                        "`{what}` names `steps.{id}.payload`, but `{id}` is not an earlier `signal` step or an `agent` step with a `result`."
                    ));
                };
                if !fields.iter().any(|field| field.name == root) {
                    return Err(format!(
                        "`{what}` names `steps.{id}.payload.{path}`, but `{id}` has no field `{root}`."
                    ));
                }
            }
            Placeholder::Run | Placeholder::Workflow => {}
        }
    }
    Ok(())
}

/// Fails when a key that belongs to another kind of step is set.
fn only(kind: &str, set: &[&str], allowed: &[&str]) -> Result<(), String> {
    match set.iter().find(|key| !allowed.contains(key)) {
        Some(key) => Err(format!("`{key}` does not apply to a `{kind}` step.")),
        None => Ok(()),
    }
}

fn parse_retry(raw: RawRetry) -> Result<RetryPolicy, String> {
    let attempts = u32::try_from(raw.attempts)
        .ok()
        .filter(|attempts| (2..=MAX_ATTEMPTS).contains(attempts))
        .ok_or_else(|| {
            format!(
                "`retry.attempts` counts every run of the step, the first included: 2 to {MAX_ATTEMPTS}."
            )
        })?;
    let pause = |key: &str, value: Option<String>| {
        match value {
        None => Ok(None),
        Some(value) => parse_duration(&value)
            .filter(|pause| *pause <= MAX_RETRY_DELAY)
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "`retry.{key} = \"{value}\"` must be a duration such as \"30s\" or \"5m\", at most 24h."
                )
            }),
    }
    };
    let delay = pause("delay", raw.delay)?.unwrap_or(DEFAULT_RETRY_DELAY);
    let backoff = match raw.backoff.as_deref() {
        None | Some("exponential") => Backoff::Exponential,
        Some("fixed") => Backoff::Fixed,
        Some(other) => {
            return Err(format!(
                "`retry.backoff = \"{other}\"` must be exponential or fixed."
            ));
        }
    };
    let max_delay = match pause("max_delay", raw.max_delay)? {
        Some(_) if backoff == Backoff::Fixed => {
            return Err("`retry.max_delay` only applies to an exponential `backoff`.".into());
        }
        Some(max_delay) if max_delay < delay => {
            return Err("`retry.max_delay` is shorter than `retry.delay`.".into());
        }
        Some(max_delay) => max_delay,
        None => DEFAULT_MAX_RETRY_DELAY.max(delay),
    };
    Ok(RetryPolicy {
        attempts,
        delay,
        backoff,
        max_delay,
    })
}

/// Parses a wait's time limit, up to [`MAX_WAIT`].
fn wait_timeout(raw: Option<String>) -> Result<Option<Duration>, String> {
    match raw {
        None => Ok(None),
        Some(value) => parse_wait(&value)
            .map(Some)
            .map_err(|error| format!("`timeout`: {error}")),
    }
}

/// Parses `timeout` with `on_timeout`.
fn wait_limit(
    timeout: Option<String>,
    on_timeout: Option<String>,
) -> Result<Option<WaitLimit>, String> {
    let carry_on = match on_timeout.as_deref() {
        None | Some("fail") => false,
        Some("continue") => true,
        Some(other) => {
            return Err(format!(
                "`on_timeout = \"{other}\"` must be fail or continue."
            ));
        }
    };
    match wait_timeout(timeout)? {
        Some(timeout) => Ok(Some(WaitLimit { timeout, carry_on })),
        None if on_timeout.is_some() => Err("`on_timeout` needs a `timeout`.".into()),
        None => Ok(None),
    }
}

/// A wait of up to [`MAX_WAIT`], as a file or a rendered template gives it.
pub fn parse_wait(value: &str) -> Result<Duration, String> {
    parse_duration(value)
        .filter(|wait| *wait <= MAX_WAIT)
        .ok_or_else(|| {
            format!(
                "\"{value}\" is not a duration such as \"90s\", \"10m\", \"2h\" or \"3d\", at most {} days.",
                MAX_WAIT.as_secs() / 86_400
            )
        })
}

/// A moment, as a file or a rendered template gives it.
pub fn parse_moment(value: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(value.trim())
        .map(|at| at.with_timezone(&chrono::Utc))
        .map_err(|_| {
            format!(
                "\"{value}\" is not a date and time with its offset, such as \"2027-01-05T09:00:00+01:00\"."
            )
        })
}

fn parse_signal_fields(raw: BTreeMap<String, String>) -> Result<Vec<WorkflowSignalField>, String> {
    if raw.len() > MAX_SIGNAL_FIELDS {
        return Err(format!(
            "a signal may carry at most {MAX_SIGNAL_FIELDS} fields."
        ));
    }
    raw.into_iter()
        .map(|(name, spec)| {
            if !valid_field_name(&name) {
                return Err(format!(
                    "`fields.{name}`: a name starts with a letter or _ and uses only letters, digits and _."
                ));
            }
            let (kind, required) = match spec.strip_suffix('?') {
                Some(kind) => (kind, false),
                None => (spec.as_str(), true),
            };
            let kind = enum_from_str::<WorkflowSignalFieldKind>(kind).ok_or_else(|| {
                format!(
                    "`fields.{name} = \"{spec}\"` must be string, number, integer, boolean or json, with a ? at the end when the field may be left out."
                )
            })?;
            Ok(WorkflowSignalField {
                name,
                kind,
                required,
            })
        })
        .collect()
}

fn parse_step(id: &str, raw: RawStep, scope: &Scope, earlier: &[String]) -> Result<Step, String> {
    let keys = raw.keys();
    let condition = match raw.condition {
        None => None,
        Some(condition) => {
            let ops = [
                (ConditionOp::Equals, condition.equals),
                (ConditionOp::NotEquals, condition.not_equals),
                (ConditionOp::Contains, condition.contains),
                (ConditionOp::NotContains, condition.not_contains),
            ];
            let mut chosen = ops
                .into_iter()
                .filter_map(|(op, operand)| operand.map(|o| (op, o)));
            let (op, operand) = chosen
                .next()
                .ok_or("`if` needs one of `equals`, `not_equals`, `contains` or `not_contains`.")?;
            if chosen.next().is_some() {
                return Err("`if` takes one comparison, not several.".into());
            }
            check_template(&condition.value, "if.value", scope, earlier)?;
            check_template(&operand, "if", scope, earlier)?;
            Some(Condition {
                value: condition.value,
                op,
                operand,
            })
        }
    };

    let action = match raw.kind.as_str() {
        "agent" => {
            only(
                "agent",
                &keys,
                &[
                    "harness",
                    "agent",
                    "model",
                    "prompt",
                    "mode",
                    "project",
                    "timeout",
                    "retry",
                    "machine",
                    "thread",
                    "result",
                    "corrections",
                    "wait_for",
                    "quiet",
                ],
            )?;
            if let Some(thread) = &raw.thread {
                check_thread(thread, &keys, scope, earlier)?;
            }
            let harness: Option<HarnessKind> = match raw.harness {
                Some(name) => Some(enum_from_str(&name).ok_or_else(|| {
                    format!("`harness = \"{name}\"` is not a harness rein knows.")
                })?),
                None if raw.thread.is_some() => None,
                None => return Err("an agent step needs `harness`.".into()),
            };
            if harness == Some(HarnessKind::Acp) && raw.agent.is_none() {
                return Err("an `acp` agent step needs `agent`, the configured agent's id.".into());
            }
            let machine = raw.machine.map(check_machine).transpose()?;
            let project = match raw.project.filter(|project| !project.trim().is_empty()) {
                Some(project) => project.trim().to_owned(),
                None if raw.thread.is_some() => String::new(),
                None => {
                    return Err("an agent step needs `project`, the folder it works in.".into());
                }
            };
            // On another computer it is a project there, looked up there.
            if raw.thread.is_none() && machine.is_none() {
                check_folder(&project)?;
            }
            let prompt = raw
                .prompt
                .filter(|prompt| !prompt.trim().is_empty())
                .ok_or("an agent step needs `prompt`.")?;
            check_template(&prompt, "prompt", scope, earlier)?;
            let mode = match raw.mode {
                // A continued thread keeps its own mode; `mode` can only
                // lower it.
                None if raw.thread.is_some() => RuntimeMode::FullAccess,
                None => RuntimeMode::ApprovalRequired,
                Some(mode) => enum_from_str(&mode).ok_or_else(|| {
                    format!(
                        "`mode = \"{mode}\"` must be approval_required, auto_accept_edits, plan or full_access."
                    )
                })?,
            };
            let timeout = step_timeout(raw.timeout, DEFAULT_AGENT_TIMEOUT, MAX_AGENT_TIMEOUT)?;
            let follow = parse_follow(raw.wait_for, raw.quiet)?;
            if follow.is_some() && machine.is_some() {
                return Err(
                    "`wait_for` only works on this computer, not with `machine`: another computer ends the step with its turn."
                        .into(),
                );
            }
            Action::Agent(AgentStep {
                harness,
                agent_id: raw.agent,
                model: raw
                    .model
                    .map(|model| model.trim().to_owned())
                    .filter(|model| !model.is_empty())
                    .unwrap_or_else(|| "default".to_owned()),
                project,
                prompt,
                mode,
                timeout,
                machine,
                thread: raw.thread,
                result: parse_result(raw.result, raw.corrections)?,
                follow,
            })
        }
        "shell" => {
            only(
                "shell",
                &keys,
                &[
                    "project",
                    "timeout",
                    "command",
                    "shell",
                    "env",
                    "stdin",
                    "continue_on_error",
                    "retry",
                ],
            )?;
            let project = raw
                .project
                .filter(|project| !project.trim().is_empty())
                .ok_or("a shell step needs `project`, the folder it runs in.")?;
            check_folder(&project)?;
            let command = raw
                .command
                .filter(|command| !command.trim().is_empty())
                .ok_or("a shell step needs `command`.")?;
            // A command is never a template: a value spliced into command text
            // is how a webhook body becomes a second command. Values travel as
            // environment variables or standard input instead.
            if command.contains("{{") {
                return Err(
                    "`command` cannot contain {{…}} placeholders. Put the value in `env` (for example `env = { URL = \"{{payload.url}}\" }`) and read it as \"$URL\" (sh) or $env:URL (PowerShell)."
                        .into(),
                );
            }
            let shell = match raw.shell {
                None => ShellKind::platform_default(),
                Some(shell) => ShellKind::parse(&shell).ok_or_else(|| {
                    format!("`shell = \"{shell}\"` must be sh, bash, pwsh or powershell.")
                })?,
            };
            let env = raw.env.unwrap_or_default();
            if env.len() > MAX_ENV {
                return Err(format!("a shell step may set at most {MAX_ENV} variables."));
            }
            for (key, value) in &env {
                if !valid_env_name(key) {
                    return Err(format!(
                        "`env.{key}`: a variable name uses letters, digits and _, and cannot start with REIN_."
                    ));
                }
                if value.contains("{{") && startup_env(key) {
                    return Err(format!(
                        "`env.{key}` changes how the shell or a program starts, so it cannot take a {{{{…}}}} value. Use another name, such as `env = {{ VALUE = \"…\" }}`, and read it in the command."
                    ));
                }
                check_template(value, &format!("env.{key}"), scope, earlier)?;
            }
            if let Some(stdin) = &raw.stdin {
                check_template(stdin, "stdin", scope, earlier)?;
            }
            let timeout = step_timeout(raw.timeout, DEFAULT_SHELL_TIMEOUT, MAX_SHELL_TIMEOUT)?;
            Action::Shell(ShellStep {
                project,
                command,
                shell,
                env,
                stdin: raw.stdin,
                timeout,
                continue_on_error: raw.continue_on_error.unwrap_or(false),
            })
        }
        "ask" => {
            only(
                "ask",
                &keys,
                &["title", "body", "choices", "timeout", "on_timeout"],
            )?;
            let title = raw
                .title
                .filter(|title| !title.trim().is_empty())
                .ok_or("an ask step needs `title`, the question.")?;
            check_template(&title, "title", scope, earlier)?;
            if let Some(body) = &raw.body {
                check_template(body, "body", scope, earlier)?;
            }
            let choices = raw.choices.ok_or("an ask step needs `choices`.")?;
            if !(2..=6).contains(&choices.len()) {
                return Err("`choices` needs between 2 and 6 answers.".into());
            }
            let mut seen = HashSet::new();
            for choice in &choices {
                let trimmed = choice.trim();
                if trimmed.is_empty() || trimmed.chars().count() > 60 || trimmed != choice {
                    return Err(
                        "each choice is 1 to 60 characters, without spaces at either end.".into(),
                    );
                }
                if !seen.insert(choice.clone()) {
                    return Err(format!("the choice `{choice}` is listed twice."));
                }
            }
            Action::Ask(AskStep {
                title,
                body: raw.body,
                choices,
                limit: wait_limit(raw.timeout, raw.on_timeout)?,
            })
        }
        "stop" => {
            only("stop", &keys, &["reason"])?;
            let reason = raw
                .reason
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or_else(|| "Stopped by the workflow.".to_owned());
            check_template(&reason, "reason", scope, earlier)?;
            Action::Stop { reason }
        }
        "workflow" => {
            only(
                "workflow",
                &keys,
                &["workflow", "payload", "timeout", "retry"],
            )?;
            let workflow = raw
                .workflow
                .ok_or("a workflow step needs `workflow`, the name of the one it runs.")?;
            if !valid_name(&workflow) {
                return Err(format!(
                    "`workflow = \"{workflow}\"` is not a workflow's name. Use its file name without .toml."
                ));
            }
            if workflow == scope.workflow {
                return Err("a workflow cannot run itself.".into());
            }
            let payload = raw.payload.unwrap_or_default();
            if payload.len() > MAX_PAYLOAD_FIELDS {
                return Err(format!(
                    "`payload` may have at most {MAX_PAYLOAD_FIELDS} fields."
                ));
            }
            for (key, value) in &payload {
                if !valid_field_name(key) {
                    return Err(format!(
                        "`payload.{key}`: a name starts with a letter or _ and uses only letters, digits and _."
                    ));
                }
                check_template(value, &format!("payload.{key}"), scope, earlier)?;
            }
            Action::Workflow(CallStep {
                workflow,
                payload,
                timeout: wait_timeout(raw.timeout)?,
            })
        }
        "sleep" => {
            only("sleep", &keys, &["duration", "until"])?;
            match (raw.duration, raw.until) {
                (Some(duration), None) => {
                    check_template(&duration, "duration", scope, earlier)?;
                    if !duration.contains("{{") {
                        parse_wait(&duration).map_err(|error| format!("`duration`: {error}"))?;
                    }
                    Action::Sleep(SleepStep::For(duration))
                }
                (None, Some(until)) => {
                    check_template(&until, "until", scope, earlier)?;
                    if !until.contains("{{") {
                        parse_moment(&until).map_err(|error| format!("`until`: {error}"))?;
                    }
                    Action::Sleep(SleepStep::Until(until))
                }
                _ => return Err("a sleep step needs one of `duration` or `until`.".into()),
            }
        }
        "signal" => {
            only(
                "signal",
                &keys,
                &["signal", "fields", "timeout", "on_timeout"],
            )?;
            let name = raw
                .signal
                .ok_or("a signal step needs `signal`, the name it waits for.")?;
            if !valid_signal_name(&name) {
                return Err(format!(
                    "`signal = \"{name}\"`: a name starts with a letter or digit and uses only letters, digits, - _ and . (at most 64)."
                ));
            }
            Action::Signal(SignalStep {
                name,
                fields: parse_signal_fields(raw.fields.unwrap_or_default())?,
                limit: wait_limit(raw.timeout, raw.on_timeout)?,
            })
        }
        other => {
            return Err(format!(
                "`kind = \"{other}\"` must be agent, shell, ask, stop, workflow, sleep or signal."
            ));
        }
    };
    Ok(Step {
        id: id.to_owned(),
        condition,
        retry: raw.retry.map(parse_retry).transpose()?,
        action,
    })
}

/// Checks an agent step's `thread`: the id of one of the person's threads, or
/// exactly an earlier step's thread. A payload can never choose it, so a
/// webhook cannot point the step at another thread.
fn check_thread(
    thread: &str,
    keys: &[&str],
    scope: &Scope,
    earlier: &[String],
) -> Result<(), String> {
    if let Some(key) = keys
        .iter()
        .find(|key| matches!(**key, "harness" | "agent" | "model" | "project" | "machine"))
    {
        return Err(format!(
            "`{key}` does not apply with `thread`: the thread keeps its own."
        ));
    }
    let thread = thread.trim();
    let named = template::placeholders(thread).map_err(|error| format!("`thread`: {error}"))?;
    match named.as_slice() {
        [] if !thread.is_empty()
            && thread.len() <= 128
            && !thread.contains(|c: char| c.is_whitespace() || c.is_control()) =>
        {
            Ok(())
        }
        [
            Placeholder::Step {
                id,
                field: StepField::Thread,
            },
        ] if thread.starts_with("{{") && thread.ends_with("}}") => {
            check_template(thread, "thread", scope, earlier)?;
            if scope.threads.contains(id) {
                Ok(())
            } else {
                Err(format!(
                    "`thread` names `steps.{id}`, which is not an `agent` step on this computer."
                ))
            }
        }
        _ => Err(
            "`thread` must be a thread's id or an earlier step's, as \"{{steps.<id>.thread}}\"."
                .into(),
        ),
    }
}

fn check_machine(machine: String) -> Result<String, String> {
    let machine = machine.trim();
    if machine.is_empty()
        || machine.chars().count() > 200
        || machine.contains("{{")
        || machine.chars().any(char::is_control)
    {
        return Err("`machine` must be the name or id of one of your computers.".into());
    }
    Ok(machine.to_owned())
}

fn parse_result(
    raw: Option<toml::Value>,
    corrections: Option<i64>,
) -> Result<Option<ResultSpec>, String> {
    let Some(raw) = raw else {
        return match corrections {
            Some(_) => Err("`corrections` needs a `result`.".into()),
            None => Ok(None),
        };
    };
    let corrections = match corrections {
        None => DEFAULT_CORRECTIONS,
        Some(count) => u32::try_from(count)
            .ok()
            .filter(|count| *count <= MAX_CORRECTIONS)
            .ok_or_else(|| format!("`corrections` must be between 0 and {MAX_CORRECTIONS}."))?,
    };
    let schema = ResultSchema::parse(&raw).map_err(|error| format!("`result`: {error}"))?;
    Ok(Some(ResultSpec {
        schema,
        corrections,
    }))
}

fn parse_follow(
    wait_for: Option<Vec<String>>,
    quiet: Option<String>,
) -> Result<Option<Follow>, String> {
    let Some(wait_for) = wait_for else {
        return match quiet {
            Some(_) => Err("`quiet` needs `wait_for`.".into()),
            None => Ok(None),
        };
    };
    let mut follow = Follow {
        pull_request: false,
        background: false,
        quiet: match quiet {
            None => DEFAULT_QUIET,
            Some(value) => parse_duration(&value)
                .filter(|quiet| *quiet <= MAX_AGENT_TIMEOUT)
                .ok_or_else(|| {
                    format!(
                        "`quiet = \"{value}\"` must be a duration such as \"90s\" or \"10m\", at most {}h.",
                        MAX_AGENT_TIMEOUT.as_secs() / 3600
                    )
                })?,
        },
    };
    for what in &wait_for {
        match what.as_str() {
            "pull_request" => follow.pull_request = true,
            "background" => follow.background = true,
            other => {
                return Err(format!(
                    "`wait_for` names `{other}`; it lists pull_request, background or both."
                ));
            }
        }
    }
    if wait_for.is_empty() {
        return Err("`wait_for` must list pull_request, background or both.".into());
    }
    Ok(Some(follow))
}

pub(super) fn check_folder(project: &str) -> Result<(), String> {
    let expanded = super::expand_home(project);
    if !std::path::Path::new(&expanded).is_absolute() {
        return Err(format!(
            "`project = \"{project}\"` must be an absolute path or start with ~/."
        ));
    }
    Ok(())
}

fn step_timeout(raw: Option<String>, default: Duration, max: Duration) -> Result<Duration, String> {
    match raw {
        None => Ok(default),
        Some(value) => parse_duration(&value)
            .filter(|duration| *duration <= max)
            .ok_or_else(|| {
                format!(
                    "`timeout = \"{value}\"` must be a duration such as \"90s\", \"10m\" or \"2h\", at most {}h.",
                    max.as_secs() / 3600
                )
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute folder on every platform (`C:/…` is absolute on Windows,
    /// `/…` everywhere else).
    #[cfg(windows)]
    const PROJECT: &str = "C:/work/app";
    #[cfg(not(windows))]
    const PROJECT: &str = "/work/app";

    fn example() -> String {
        EXAMPLE.replace("@PROJECT@", PROJECT)
    }

    const EXAMPLE: &str = r#"
version = 2
title = "Release"
description = "Tests, notes, a question, then the tag."
concurrency = 2

[[payload]]
name = "tag"
label = "Version tag"
required = true
default = "v1.0.0"

[trigger]
daily = "09:30"
timezone = "Europe/Berlin"
webhook = true

[[steps]]
id = "tests"
kind = "shell"
project = "@PROJECT@"
command = 'bun test && echo "$TAG"'
env = { TAG = "{{payload.tag}}" }
timeout = "20m"

[[steps]]
id = "notes"
kind = "agent"
harness = "claude_code"
project = "~/code/app"
prompt = "Write release notes for {{payload.tag}}. Tests said: {{steps.tests.output}}"

[[steps]]
id = "ship"
kind = "ask"
title = "Ship {{payload.tag}}?"
body = "{{steps.notes.output}}"
choices = ["Ship", "Hold"]

[[steps]]
kind = "stop"
if = { value = "{{steps.ship.choice}}", equals = "Hold" }
reason = "Held back"
"#;

    #[test]
    fn a_full_definition_parses() {
        let definition = parse("release", &example()).expect("parses");
        assert_eq!(definition.version, 2);
        assert_eq!(definition.title, "Release");
        assert_eq!(definition.concurrency, 2);
        assert_eq!(definition.payload[0].label, "Version tag");
        assert!(definition.trigger.webhook);
        assert_eq!(
            definition.trigger.schedule,
            Some(ScheduleSpec::Daily {
                time: "09:30".into()
            })
        );
        assert_eq!(definition.steps.len(), 4);
        assert_eq!(definition.steps[3].id, "step-4");
        let Action::Agent(agent) = &definition.steps[1].action else {
            panic!("an agent step");
        };
        // No hard-coded model: the harness's own default alias.
        assert_eq!(agent.model, "default");
        assert_eq!(agent.mode, RuntimeMode::ApprovalRequired);
        let Action::Shell(shell) = &definition.steps[0].action else {
            panic!("a shell step");
        };
        assert_eq!(shell.timeout, Duration::from_secs(20 * 60));
        assert_eq!(shell.env["TAG"], "{{payload.tag}}");
        assert!(definition.steps[3].condition.is_some());
    }

    #[test]
    fn a_placeholder_in_a_shell_command_is_refused() {
        let source = r#"
version = 1
[[payload]]
name = "url"
[[steps]]
kind = "shell"
project = "@PROJECT@"
command = "curl {{payload.url}}"
"#
        .replace("@PROJECT@", PROJECT);
        let error = parse("w", &source).unwrap_err();
        assert!(error.contains("cannot contain"), "{error}");
        assert!(error.contains("env"), "{error}");
    }

    #[test]
    fn a_later_or_unknown_step_cannot_be_read() {
        let source = r#"
version = 1
[[steps]]
id = "a"
kind = "ask"
title = "{{steps.b.output}}"
choices = ["Yes", "No"]
[[steps]]
id = "b"
kind = "stop"
"#;
        let error = parse("w", source).unwrap_err();
        assert!(error.contains("not an earlier step"), "{error}");
    }

    #[test]
    fn a_repository_trigger_names_its_events_and_project() {
        let source = |trigger: &str| {
            format!(
                "version = 1\n[trigger]\n{trigger}\n[[steps]]\nkind = \"stop\"\nreason = \"{{{{payload.event.title}}}}\"\n"
            )
        };
        let both = parse(
            "w",
            &source(
                "on = [\"issue_opened\", \"pull_request_opened\", \"issue_opened\"]\nproject = \"~/app\"\naccount = \"octo\"",
            ),
        )
        .expect("both events");
        assert_eq!(
            both.trigger.events,
            Some(EventTrigger {
                kinds: vec![
                    WorkflowEventKind::IssueOpened,
                    WorkflowEventKind::PullRequestOpened
                ],
                project: "~/app".into(),
                account: Some("octo".into()),
            })
        );
        for (trigger, part) in [
            ("webhook = true", "payload.event"),
            ("project = \"~/app\"", "only applies with `on`"),
            ("on = [\"issue_opened\"]", "needs `project`"),
            ("on = []\nproject = \"~/app\"", "needs issue_opened"),
            ("on = [\"push\"]\nproject = \"~/app\"", "must be"),
            ("on = [\"issue_opened\"]\nproject = \"app\"", "absolute"),
        ] {
            let error = parse("w", &source(trigger)).expect_err(trigger);
            assert!(error.contains(part), "{trigger}: {error}");
        }
        let field = |field: &str| {
            format!(
                "version = 1\n[trigger]\non = [\"issue_opened\"]\nproject = \"~/app\"\n[[payload]]\n{field}\n[[steps]]\nkind = \"stop\"\n"
            )
        };
        assert!(parse("w", &field("name = \"event\"")).is_err());
        assert!(parse("w", &field("name = \"tag\"\nrequired = true")).is_err());
        parse("w", &field("name = \"tag\"")).expect("an optional field");
    }

    #[test]
    fn an_undeclared_payload_field_is_refused_unless_a_webhook_supplies_it() {
        let source = |webhook: bool| {
            format!(
                "version = 1\n[trigger]\nwebhook = {webhook}\n[[steps]]\nkind = \"stop\"\nreason = \"{{{{payload.body.action}}}}\"\n"
            )
        };
        assert!(
            parse("w", &source(false))
                .unwrap_err()
                .contains("no payload field")
        );
        parse("w", &source(true)).expect("a webhook run has payload.body");
    }

    #[test]
    fn unknown_keys_and_kinds_are_reported_with_a_line() {
        let error = parse("w", "version = 1\ncolour = \"red\"\n").unwrap_err();
        assert!(error.starts_with("Line 2:"), "{error}");
        let error = parse("w", "version = 1\n[[steps]]\nkind = \"deploy\"\n").unwrap_err();
        assert!(
            error.contains("must be agent, shell, ask, stop, workflow, sleep or signal"),
            "{error}"
        );
        let error = parse(
            "w",
            "version = 1\n[[steps]]\nkind = \"stop\"\ncommand = \"ls\"\n",
        )
        .unwrap_err();
        assert!(error.contains("does not apply"), "{error}");
    }

    #[test]
    fn version_names_and_limits_are_checked() {
        assert!(parse("w", "version = 0\n[[steps]]\nkind = \"stop\"\n").is_err());
        assert!(parse("../w", "version = 1\n[[steps]]\nkind = \"stop\"\n").is_err());
        assert!(parse(".w", "version = 1\n[[steps]]\nkind = \"stop\"\n").is_err());
        assert!(
            parse("w", "version = 1\n")
                .unwrap_err()
                .contains("at least one")
        );
        assert!(
            parse(
                "w",
                "version = 1\nconcurrency = 0\n[[steps]]\nkind = \"stop\"\n"
            )
            .is_err()
        );
        let error = parse(
            "w",
            "version = 1\n[trigger]\ncron = \"0 9 * * 1\"\ndaily = \"09:00\"\n[[steps]]\nkind = \"stop\"\n",
        )
        .unwrap_err();
        assert!(error.contains("not several"), "{error}");
        assert!(
            parse(
                "w",
                "version = 1\n[trigger]\ncron = \"61 * * * *\"\n[[steps]]\nkind = \"stop\"\n"
            )
            .is_err()
        );
        // A cron that parses but names a day that never comes is refused, in
        // the zone it runs in.
        let never = parse(
            "w",
            "version = 1\n[trigger]\ncron = \"0 0 31 2 *\"\ntimezone = \"Asia/Tokyo\"\n[[steps]]\nkind = \"stop\"\n",
        )
        .unwrap_err();
        assert!(never.starts_with("`[trigger]`"), "{never}");
        parse(
            "w",
            "version = 1\n[trigger]\ncron = \"0 0 29 2 *\"\ntimezone = \"Asia/Tokyo\"\n[[steps]]\nkind = \"stop\"\n",
        )
        .expect("a leap day comes round");
        let every = parse(
            "w",
            "version = 1\n[trigger]\nevery = \"90m\"\n[[steps]]\nkind = \"stop\"\n",
        )
        .expect("parses");
        assert_eq!(
            every.trigger.schedule,
            Some(ScheduleSpec::Every {
                count: 90,
                unit: IntervalUnit::Minutes
            })
        );
    }

    #[test]
    fn ask_choices_are_checked() {
        let source = |choices: &str| {
            format!(
                "version = 1\n[[steps]]\nkind = \"ask\"\ntitle = \"Go?\"\nchoices = {choices}\n"
            )
        };
        assert!(parse("w", &source("[\"Yes\"]")).is_err());
        assert!(parse("w", &source("[\"Yes\", \"Yes\"]")).is_err());
        assert!(parse("w", &source("[\"Yes\", \" No\"]")).is_err());
        parse("w", &source("[\"Yes\", \"No\"]")).expect("two choices");
    }

    #[test]
    fn env_names_cannot_shadow_rein_variables() {
        let error = parse(
            "w",
            &format!(
                "version = 1\n[[steps]]\nkind = \"shell\"\nproject = \"{PROJECT}\"\ncommand = \"ls\"\nenv = {{ REIN_RUN_ID = \"x\" }}\n"
            ),
        )
        .unwrap_err();
        assert!(error.contains("REIN_"), "{error}");
    }

    #[test]
    fn a_dynamic_value_cannot_steer_how_a_command_starts() {
        let source = |name: &str, value: &str| {
            format!(
                "version = 1\n[[payload]]\nname = \"x\"\n[[steps]]\nkind = \"shell\"\nproject = \"{PROJECT}\"\ncommand = \"ls\"\nenv = {{ {name} = \"{value}\" }}\n"
            )
        };
        for name in [
            "BASH_ENV",
            "ENV",
            "PATH",
            "Path",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "PYTHONPATH",
            "NODE_OPTIONS",
            "PSModulePath",
            "BASH_FUNC_ls",
            "GIT_SSH_COMMAND",
            "PERL5OPT",
        ] {
            let error = parse("w", &source(name, "{{payload.x}}")).unwrap_err();
            assert!(error.contains("cannot take"), "{name}: {error}");
        }
        // The same names with a fixed value are the author's choice.
        parse("w", &source("PATH", "/usr/bin")).expect("a fixed PATH");
        parse("w", &source("NODE_OPTIONS", "--max-old-space-size=4096")).expect("fixed");
        // Ordinary names take payload values.
        parse("w", &source("TITLE", "{{payload.x}}")).expect("an ordinary name");
        parse("w", &source("PATH_TO_FILE", "{{payload.x}}")).expect("not PATH");
    }

    #[test]
    fn workflow_sleep_and_signal_steps_parse() {
        let definition = parse(
            "w",
            r#"
version = 1
tags = ["release", "app", "release"]
subject = "app@{{payload.tag}}"
[[payload]]
name = "tag"
[[steps]]
id = "child"
kind = "workflow"
workflow = "deploy"
payload = { version = "{{payload.tag}}" }
timeout = "2d"
retry = { attempts = 3, delay = "30s", max_delay = "1m" }
[[steps]]
id = "settle"
kind = "sleep"
duration = "10m"
[[steps]]
id = "later"
kind = "sleep"
until = "2027-01-05T09:00:00+01:00"
[[steps]]
id = "done"
kind = "signal"
signal = "deploy.finished"
fields = { url = "string", ok = "boolean", note = "string?", extra = "json?" }
timeout = "24h"
on_timeout = "continue"
[[steps]]
kind = "stop"
reason = "{{steps.done.payload.url}} {{steps.done.payload.extra.id}} {{steps.child.output}}"
"#,
        )
        .expect("parses");
        assert_eq!(definition.tags, ["release", "app"]);
        assert_eq!(definition.subject.as_deref(), Some("app@{{payload.tag}}"));
        let Action::Workflow(call) = &definition.steps[0].action else {
            panic!("a workflow step");
        };
        assert_eq!(call.workflow, "deploy");
        assert_eq!(call.timeout, Some(Duration::from_secs(2 * 86_400)));
        let retry = definition.steps[0].retry.as_ref().expect("a retry");
        assert_eq!(retry.attempts, 3);
        assert_eq!(retry.pause_after(1), Duration::from_secs(30));
        assert_eq!(retry.pause_after(2), Duration::from_secs(60));
        assert_eq!(retry.pause_after(9), Duration::from_secs(60), "capped");
        assert_eq!(definition.steps[0].info().attempts, Some(3));
        assert_eq!(definition.steps[1].kind(), WorkflowStepKind::Sleep);
        let Action::Signal(signal) = &definition.steps[3].action else {
            panic!("a signal step");
        };
        let fields: Vec<(&str, bool)> = signal
            .fields
            .iter()
            .map(|field| (field.name.as_str(), field.required))
            .collect();
        assert_eq!(
            fields,
            [
                ("extra", false),
                ("note", false),
                ("ok", true),
                ("url", true)
            ]
        );
        assert_eq!(
            signal.limit,
            Some(WaitLimit {
                timeout: Duration::from_secs(86_400),
                carry_on: true
            })
        );
    }

    #[test]
    fn mistakes_in_the_new_steps_are_reported() {
        let step = |body: &str| format!("version = 1\n[[steps]]\nid = \"a\"\n{body}\n");
        for (body, expected) in [
            ("kind = \"workflow\"", "needs `workflow`"),
            ("kind = \"workflow\"\nworkflow = \"w\"", "cannot run itself"),
            (
                "kind = \"workflow\"\nworkflow = \"../x\"",
                "not a workflow's name",
            ),
            (
                "kind = \"workflow\"\nworkflow = \"x\"\ncommand = \"ls\"",
                "does not apply",
            ),
            ("kind = \"sleep\"", "one of `duration` or `until`"),
            ("kind = \"sleep\"\nduration = \"soon\"", "`duration`"),
            ("kind = \"sleep\"\nduration = \"400d\"", "365 days"),
            ("kind = \"sleep\"\nuntil = \"tomorrow\"", "`until`"),
            ("kind = \"signal\"", "needs `signal`"),
            ("kind = \"signal\"\nsignal = \"a b\"", "`signal = "),
            (
                "kind = \"signal\"\nsignal = \"x\"\nfields = { n = \"text\" }",
                "must be string",
            ),
            (
                "kind = \"signal\"\nsignal = \"x\"\non_timeout = \"continue\"",
                "needs a `timeout`",
            ),
            (
                "kind = \"sleep\"\nduration = \"1m\"\nretry = { attempts = 2 }",
                "does not apply",
            ),
            (
                "kind = \"workflow\"\nworkflow = \"x\"\nretry = { attempts = 1 }",
                "`retry.attempts`",
            ),
            (
                "kind = \"workflow\"\nworkflow = \"x\"\nretry = { attempts = 2, delay = \"5m\", max_delay = \"1m\" }",
                "shorter than",
            ),
        ] {
            let error = parse("w", &step(body)).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
        let error = parse(
            "w",
            "version = 1\n[[steps]]\nid = \"a\"\nkind = \"signal\"\nsignal = \"x\"\n[[steps]]\nid = \"b\"\nkind = \"signal\"\nsignal = \"x\"\nfields = { n = \"number\" }\n",
        )
        .unwrap_err();
        assert!(error.contains("other `fields`"), "{error}");
        let error = parse(
            "w",
            "version = 1\n[[steps]]\nid = \"a\"\nkind = \"signal\"\nsignal = \"x\"\n[[steps]]\nkind = \"stop\"\nreason = \"{{steps.a.payload.n}}\"\n",
        )
        .unwrap_err();
        assert!(error.contains("no field `n`"), "{error}");
        let error = parse(
            "w",
            "version = 1\ntags = [\"has space\"]\n[[steps]]\nkind = \"stop\"\n",
        )
        .unwrap_err();
        assert!(error.contains("`tags`"), "{error}");
        let error = parse(
            "w",
            "version = 1\nsubject = \"{{payload.x}}\"\n[[steps]]\nkind = \"stop\"\n",
        )
        .unwrap_err();
        assert!(error.contains("`subject`"), "{error}");
    }

    #[test]
    fn a_question_can_time_out() {
        let definition = parse(
            "w",
            "version = 1\n[[steps]]\nkind = \"ask\"\ntitle = \"Go?\"\nchoices = [\"Yes\", \"No\"]\ntimeout = \"3d\"\n",
        )
        .expect("parses");
        let Action::Ask(ask) = &definition.steps[0].action else {
            panic!("an ask step");
        };
        assert_eq!(
            ask.limit,
            Some(WaitLimit {
                timeout: Duration::from_secs(3 * 86_400),
                carry_on: false
            })
        );
    }

    #[test]
    fn a_subject_is_one_short_line() {
        assert_eq!(tidy_subject(" a\n b\u{7} "), Some("a b".into()));
        assert_eq!(tidy_subject(" \n"), None);
        assert_eq!(
            tidy_subject(&"x".repeat(500)).map(|subject| subject.len()),
            Some(WORKFLOW_SUBJECT_MAX_CHARS)
        );
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("m"), None);
    }

    fn agent_step(body: &str) -> Result<AgentStep, String> {
        let source = format!(
            "version = 1\n[[steps]]\nid = \"first\"\nkind = \"agent\"\nharness = \"codex\"\nproject = \"{PROJECT}\"\nprompt = \"go\"\n[[steps]]\nid = \"away\"\nkind = \"agent\"\nharness = \"codex\"\nmachine = \"Studio\"\nproject = \"app\"\nprompt = \"go\"\n[[steps]]\nid = \"a\"\nkind = \"agent\"\nprompt = \"go\"\n{body}\n"
        );
        let definition = parse("w", &source)?;
        match definition
            .steps
            .into_iter()
            .next_back()
            .map(|step| step.action)
        {
            Some(Action::Agent(agent)) => Ok(agent),
            other => panic!("an agent step: {other:?}"),
        }
    }

    #[test]
    fn an_agent_step_can_name_a_linked_computer() {
        // The project is one of that computer's, so any name goes.
        let agent =
            agent_step("harness = \"claude_code\"\nmachine = \" Studio \"\nproject = \"app\"")
                .expect("parses");
        assert_eq!(agent.machine.as_deref(), Some("Studio"));
        assert_eq!(agent.project, "app");
        assert_eq!(agent.mode, RuntimeMode::ApprovalRequired);
        for (body, expected) in [
            ("harness = \"codex\"\nproject = \"app\"", "absolute path"),
            (
                "harness = \"codex\"\nproject = \"app\"\nmachine = \"{{run.id}}\"",
                "`machine`",
            ),
            (
                "harness = \"codex\"\nproject = \"app\"\nmachine = \"Studio\"\nwait_for = [\"background\"]",
                "only works on this computer",
            ),
        ] {
            let error = agent_step(body).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn an_agent_step_can_continue_a_thread_it_names_itself() {
        let agent = agent_step("thread = \"th_1\"").expect("a thread id");
        assert_eq!(agent.harness, None);
        assert_eq!(agent.mode, RuntimeMode::FullAccess, "the thread's own mode");
        let agent = agent_step("thread = \"{{steps.first.thread}}\"\nmode = \"plan\"")
            .expect("an earlier step's thread");
        assert_eq!(agent.mode, RuntimeMode::Plan);
        for (body, expected) in [
            ("thread = \"th_1\"\nharness = \"codex\"", "does not apply"),
            ("thread = \"\"", "must be a thread's id"),
            ("thread = \"{{run.id}}\"", "must be a thread's id"),
            (
                "thread = \"{{steps.first.output}}\"",
                "must be a thread's id",
            ),
            (
                "thread = \"th_{{steps.first.thread}}\"",
                "must be a thread's id",
            ),
            ("thread = \"{{steps.later.thread}}\"", "not an earlier step"),
            ("thread = \"{{steps.away.thread}}\"", "on this computer"),
        ] {
            let error = agent_step(body).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn an_agent_step_can_declare_its_result_and_a_later_step_reads_it() {
        let with = |reason: &str| {
            parse(
                "w",
                &format!(
                    "version = 1\n[[steps]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nproject = \"{PROJECT}\"\nprompt = \"go\"\n[steps.result]\ntype = \"object\"\nrequired = [\"verdict\"]\n[steps.result.properties.verdict]\nenum = [\"ship\", \"hold\"]\n[[steps]]\nkind = \"stop\"\nreason = \"{reason}\"\n"
                ),
            )
        };
        let definition = with("{{steps.a.payload.verdict}}").expect("parses");
        let Action::Agent(agent) = &definition.steps[0].action else {
            panic!("an agent step");
        };
        let result = agent.result.as_ref().expect("a result");
        assert_eq!(result.corrections, DEFAULT_CORRECTIONS);
        let error = with("{{steps.a.payload.score}}").unwrap_err();
        assert!(error.contains("no field `score`"), "{error}");

        let base = format!("harness = \"codex\"\nproject = \"{PROJECT}\"\n");
        for (body, expected) in [
            ("corrections = 1", "needs a `result`"),
            (
                "corrections = 9\nresult = { type = \"object\" }",
                "between 0 and 5",
            ),
            ("result = { type = \"string\" }", "`result`"),
        ] {
            let error = agent_step(&format!("{base}{body}")).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn an_agent_step_can_wait_for_what_its_thread_waits_for() {
        let base = format!("harness = \"codex\"\nproject = \"{PROJECT}\"\n");
        let agent = agent_step(&format!(
            "{base}wait_for = [\"pull_request\"]\nquiet = \"5m\""
        ))
        .expect("parses");
        assert_eq!(
            agent.follow,
            Some(Follow {
                pull_request: true,
                background: false,
                quiet: Duration::from_secs(300),
            })
        );
        let agent = agent_step(&format!("{base}wait_for = [\"background\"]")).expect("parses");
        assert_eq!(agent.follow.map(|follow| follow.quiet), Some(DEFAULT_QUIET));
        for (body, expected) in [
            ("quiet = \"5m\"", "needs `wait_for`"),
            ("wait_for = []", "must list"),
            ("wait_for = [\"ci\"]", "names `ci`"),
            ("wait_for = [\"background\"]\nquiet = \"soon\"", "`quiet"),
        ] {
            let error = agent_step(&format!("{base}{body}")).unwrap_err();
            assert!(error.contains(expected), "{body}: {error}");
        }
    }
}
