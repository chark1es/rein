//! The settings a policy can name.
//!
//! Each is listed by hand: a setting is manageable only once the store that
//! owns it applies and enforces the policy, so a name that would do nothing
//! is refused instead of looking managed.

use serde_json::Value;

use crate::PolicyError;

/// The daemon store a setting belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// `network-access.json`.
    Network,
    /// `worktree-settings.json`.
    Worktrees,
    /// `thread-lifecycle.json`.
    Threads,
    /// `git-settings.json`.
    Git,
    /// `mcp-agent-tools.json`.
    AgentTools,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Switch,
    /// Text without control characters or space around it; may be empty.
    Text,
    /// A path, or `null` for rein's own.
    Path,
    /// 1 to 90 days, or `null` for never.
    Days,
}

/// One setting a policy can name.
#[derive(Debug)]
pub(crate) struct Spec {
    /// Its name in the policy.
    pub(crate) name: &'static str,
    pub(crate) section: Section,
    /// Its key in the store's file.
    pub(crate) key: &'static str,
    kind: Kind,
}

const fn spec_of(name: &'static str, section: Section, key: &'static str, kind: Kind) -> Spec {
    Spec {
        name,
        section,
        key,
        kind,
    }
}

#[rustfmt::skip]
const SPECS: &[Spec] = &[
    spec_of("network.access", Section::Network, "enabled", Kind::Switch),
    spec_of("worktrees.location", Section::Worktrees, "location", Kind::Path),
    spec_of("worktrees.branchPrefix", Section::Worktrees, "branch_prefix", Kind::Text),
    spec_of("threads.autoSettleAfterDays", Section::Threads, "auto_settle_after_days", Kind::Days),
    spec_of("threads.settleOnMerge", Section::Threads, "settle_on_merge", Kind::Switch),
    spec_of("threads.keepPullRequests", Section::Threads, "keep_pull_requests", Kind::Switch),
    spec_of("threads.continueAfterRestart", Section::Threads, "continue_after_restart", Kind::Switch),
    spec_of("threads.suggestNextPrompt", Section::Threads, "suggest_next_prompt", Kind::Switch),
    spec_of("threads.groups", Section::Threads, "thread_groups", Kind::Switch),
    spec_of("threads.moves", Section::Threads, "thread_moves", Kind::Switch),
    spec_of("git.forkPullRequests", Section::Git, "fork_prs", Kind::Switch),
    spec_of("agentTools.forgeActions", Section::AgentTools, "forge_actions", Kind::Switch),
    spec_of("agentTools.threadCoordination", Section::AgentTools, "thread_coordination", Kind::Switch),
    spec_of("agentTools.projectManagement", Section::AgentTools, "project_management", Kind::Switch),
    spec_of("agentTools.environmentManagement", Section::AgentTools, "environment_management", Kind::Switch),
    spec_of("agentTools.threadMoves", Section::AgentTools, "thread_moves", Kind::Switch),
    spec_of("agentTools.appAppearance", Section::AgentTools, "app_appearance", Kind::Switch),
    spec_of("agentTools.homeWidgets", Section::AgentTools, "home_widgets", Kind::Switch),
    spec_of("agentTools.issueActions", Section::AgentTools, "issue_actions", Kind::Switch),
    spec_of("agentTools.workflowActions", Section::AgentTools, "workflow_actions", Kind::Switch),
    spec_of("agentTools.councilReview", Section::AgentTools, "council_review", Kind::Switch),
];

/// The setting with this policy name.
pub(crate) fn spec(name: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.name == name)
}

/// Refuses a name this build does not manage and a value its store would not
/// take.
pub(crate) fn check(name: &str, value: &Value) -> Result<(), PolicyError> {
    let Some(spec) = spec(name) else {
        return Err(PolicyError::new(format!(
            "settings: this rein cannot manage `{name}`"
        )));
    };
    let plain = |text: &str| text.trim() == text && !text.chars().any(char::is_control);
    let (ok, wanted) = match spec.kind {
        Kind::Switch => (value.is_boolean(), "true or false"),
        Kind::Text => (
            value.as_str().is_some_and(plain),
            "text without spaces around it",
        ),
        Kind::Path => (
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|path| !path.is_empty() && plain(path)),
            "a path, or null",
        ),
        Kind::Days => (
            value.is_null() || value.as_u64().is_some_and(|days| (1..=90).contains(&days)),
            "1 to 90, or null for never",
        ),
    };
    if ok {
        Ok(())
    } else {
        Err(PolicyError::new(format!(
            "settings: `{name}` must be {wanted}"
        )))
    }
}
