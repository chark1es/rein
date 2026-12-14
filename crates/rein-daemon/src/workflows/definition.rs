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

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use rein_protocol::{
    HarnessKind, IntervalUnit, RuntimeMode, ScheduleSpec, WorkflowPayloadField, WorkflowStepInfo,
    WorkflowStepKind,
};
use serde::Deserialize;

use super::template::{self, Placeholder};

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
    /// Active runs allowed at once.
    pub concurrency: u32,
    /// The start form.
    pub payload: Vec<WorkflowPayloadField>,
    /// What else starts it.
    pub trigger: Trigger,
    /// The steps in order.
    pub steps: Vec<Step>,
}

/// Schedule and webhook triggers. A manual start is always possible.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trigger {
    /// The schedule, reusing the scheduled-task engine's shapes.
    pub schedule: Option<ScheduleSpec>,
    /// IANA zone the schedule is read in; the daemon's when absent.
    pub timezone: Option<String>,
    /// Whether the workflow has a webhook path.
    pub webhook: bool,
}

/// One step.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// Unique id.
    pub id: String,
    /// The step runs only when this holds.
    pub condition: Option<Condition>,
    /// What it does.
    pub action: Action,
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
}

/// An `agent` step.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentStep {
    /// Harness adapter.
    pub harness: HarnessKind,
    /// ACP agent instance when the harness is ACP.
    pub agent_id: Option<String>,
    /// Model slug; `default` is the harness's own default.
    pub model: String,
    /// Project folder (absolute or `~/…`).
    pub project: String,
    /// Prompt template.
    pub prompt: String,
    /// Permission mode for the thread.
    pub mode: RuntimeMode,
    /// How long the turn may take.
    pub timeout: Duration,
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
                let harness = serde_json::to_value(agent.harness)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                format!("{harness} · {}", first_line(&agent.prompt))
            }
            Action::Shell(shell) => first_line(&shell.command),
            Action::Ask(ask) => first_line(&ask.title),
            Action::Stop { reason } => first_line(reason),
        }
    }

    /// The wire view.
    pub fn info(&self) -> WorkflowStepInfo {
        WorkflowStepInfo {
            id: self.id.clone(),
            kind: self.kind(),
            summary: self.summary(),
            conditional: self.condition.is_some(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefinition {
    version: i64,
    title: Option<String>,
    description: Option<String>,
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

    if raw.steps.is_empty() {
        return Err("A workflow needs at least one `[[steps]]` entry.".into());
    }
    if raw.steps.len() > MAX_STEPS {
        return Err(format!("A workflow may have at most {MAX_STEPS} steps."));
    }
    let scope = Scope {
        fields: field_names,
        webhook: trigger.webhook,
    };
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
    })
}

/// What templates may name.
struct Scope {
    fields: HashSet<String>,
    webhook: bool,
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
            Placeholder::Run | Placeholder::Workflow => {}
        }
    }
    Ok(())
}

/// Fails when a key that belongs to another kind of step is set.
fn refuse(kind: &str, set: &[(&str, bool)]) -> Result<(), String> {
    for (key, present) in set {
        if *present {
            return Err(format!("`{key}` does not apply to a `{kind}` step."));
        }
    }
    Ok(())
}

fn parse_step(id: &str, raw: RawStep, scope: &Scope, earlier: &[String]) -> Result<Step, String> {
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
            refuse(
                "agent",
                &[
                    ("command", raw.command.is_some()),
                    ("shell", raw.shell.is_some()),
                    ("env", raw.env.is_some()),
                    ("stdin", raw.stdin.is_some()),
                    ("continue_on_error", raw.continue_on_error.is_some()),
                    ("title", raw.title.is_some()),
                    ("body", raw.body.is_some()),
                    ("choices", raw.choices.is_some()),
                    ("reason", raw.reason.is_some()),
                ],
            )?;
            let harness_name = raw.harness.ok_or("an agent step needs `harness`.")?;
            let harness: HarnessKind = enum_from_str(&harness_name).ok_or_else(|| {
                format!("`harness = \"{harness_name}\"` is not a harness rein knows.")
            })?;
            if harness == HarnessKind::Acp && raw.agent.is_none() {
                return Err("an `acp` agent step needs `agent`, the configured agent's id.".into());
            }
            let project = raw
                .project
                .filter(|project| !project.trim().is_empty())
                .ok_or("an agent step needs `project`, the folder it works in.")?;
            check_folder(&project)?;
            let prompt = raw
                .prompt
                .filter(|prompt| !prompt.trim().is_empty())
                .ok_or("an agent step needs `prompt`.")?;
            check_template(&prompt, "prompt", scope, earlier)?;
            let mode = match raw.mode {
                None => RuntimeMode::ApprovalRequired,
                Some(mode) => enum_from_str(&mode).ok_or_else(|| {
                    format!(
                        "`mode = \"{mode}\"` must be approval_required, auto_accept_edits, plan or full_access."
                    )
                })?,
            };
            let timeout = step_timeout(raw.timeout, DEFAULT_AGENT_TIMEOUT, MAX_AGENT_TIMEOUT)?;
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
            })
        }
        "shell" => {
            refuse(
                "shell",
                &[
                    ("harness", raw.harness.is_some()),
                    ("agent", raw.agent.is_some()),
                    ("model", raw.model.is_some()),
                    ("prompt", raw.prompt.is_some()),
                    ("mode", raw.mode.is_some()),
                    ("title", raw.title.is_some()),
                    ("body", raw.body.is_some()),
                    ("choices", raw.choices.is_some()),
                    ("reason", raw.reason.is_some()),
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
            refuse(
                "ask",
                &[
                    ("harness", raw.harness.is_some()),
                    ("agent", raw.agent.is_some()),
                    ("model", raw.model.is_some()),
                    ("prompt", raw.prompt.is_some()),
                    ("mode", raw.mode.is_some()),
                    ("project", raw.project.is_some()),
                    ("timeout", raw.timeout.is_some()),
                    ("command", raw.command.is_some()),
                    ("shell", raw.shell.is_some()),
                    ("env", raw.env.is_some()),
                    ("stdin", raw.stdin.is_some()),
                    ("continue_on_error", raw.continue_on_error.is_some()),
                    ("reason", raw.reason.is_some()),
                ],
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
            })
        }
        "stop" => {
            refuse(
                "stop",
                &[
                    ("harness", raw.harness.is_some()),
                    ("agent", raw.agent.is_some()),
                    ("model", raw.model.is_some()),
                    ("prompt", raw.prompt.is_some()),
                    ("mode", raw.mode.is_some()),
                    ("project", raw.project.is_some()),
                    ("timeout", raw.timeout.is_some()),
                    ("command", raw.command.is_some()),
                    ("shell", raw.shell.is_some()),
                    ("env", raw.env.is_some()),
                    ("stdin", raw.stdin.is_some()),
                    ("continue_on_error", raw.continue_on_error.is_some()),
                    ("title", raw.title.is_some()),
                    ("body", raw.body.is_some()),
                    ("choices", raw.choices.is_some()),
                ],
            )?;
            let reason = raw
                .reason
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or_else(|| "Stopped by the workflow.".to_owned());
            check_template(&reason, "reason", scope, earlier)?;
            Action::Stop { reason }
        }
        other => {
            return Err(format!(
                "`kind = \"{other}\"` must be agent, shell, ask or stop."
            ));
        }
    };
    Ok(Step {
        id: id.to_owned(),
        condition,
        action,
    })
}

fn check_folder(project: &str) -> Result<(), String> {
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
            error.contains("must be agent, shell, ask or stop"),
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
    fn durations_parse() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("m"), None);
    }
}
