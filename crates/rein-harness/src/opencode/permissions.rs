//! The permission rules of a session and its subagents (ADR-252).
//!
//! OpenCode evaluates one list per request: the asking session's agent's
//! rules, then the session's own. The last rule that matches decides, and no
//! match asks. An agent's rules are OpenCode's defaults, the person's global
//! `permissions`, then that agent's (checked in the source of 2.2.6, the
//! oldest rein accepts, and 2.6.7).
//!
//! A blanket session rule would therefore undo what the person denied. So the
//! session gets the agent's own rules again, in their order, with what they
//! allow or ask turned into the mode's answer and every deny kept
//! ([`rules_for`]).
//!
//! - The rules come from `GET /api/agent`. A starting server registers its
//!   built-in agents before the config's rules, so a list counts only once
//!   `GET /api/plugin` names the plugin that adds them.
//! - `agent.updated` says that the rules changed: a config edit, or a server
//!   that finished starting late. They are then written again. A new event
//!   stream reads them too, since the event may have fallen into the gap.
//! - Rules read before can miss a new deny. When they cannot be read again,
//!   the session falls back to the unread ones ([`rules_unread`]) and the
//!   person is told.
//! - A subagent's session starts with a copy of its parent's rules, which are
//!   another agent's. It gets its own as soon as it is announced.

use std::collections::HashMap;
use std::time::Duration;

use rein_protocol::{HarnessKind, RuntimeMode};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{CONTROL_TIMEOUT, ensure_success, path_segment};
use crate::{HarnessError, HarnessEvent};

const KIND: HarnessKind = HarnessKind::Opencode;
/// OpenCode's plugin that adds the config's rules to the agents.
const CONFIG_AGENTS: &str = "opencode.config.agent";
/// How long a server may take to list its agents before rein goes on without
/// their rules.
const AGENTS_WAIT: Duration = Duration::from_secs(10);
const AGENTS_POLL: Duration = Duration::from_millis(100);
/// How long one read of the agents may take.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The actions the asking modes decide; every other follows the config.
const PINNED: [&str; 3] = ["shell", "edit", "external_directory"];

/// The rules of one thread's sessions, and what is needed to write them.
pub(super) struct SessionRules {
    http: reqwest::Client,
    base_url: String,
    password: String,
    directory: String,
    /// Weak: the event stream must still end with the server.
    events_tx: mpsc::WeakSender<HarnessEvent>,
    /// [`AGENTS_WAIT`], shorter in tests.
    agents_wait: Duration,
    /// Held over a whole write, so a mode switch, a new subagent and a config
    /// change never cross.
    state: tokio::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Additional folders selected for this thread.
    folders: Vec<Value>,
    /// None until the thread's session is open.
    thread: Option<Thread>,
    /// The agents as last read.
    agents: Option<Agents>,
    /// The rules rein last wrote, by session.
    written: HashMap<String, Vec<Value>>,
    /// Not every session could be given the rules it should have.
    unwritten: bool,
}

/// What a read of the agents' rules found.
enum Loaded {
    Changed,
    Unchanged,
    /// It failed: what was read before may be out of date.
    Unread,
}

struct Thread {
    session: String,
    agent: Option<String>,
    mode: RuntimeMode,
}

/// Each agent's id and rules, the default agent first.
#[derive(Debug, PartialEq)]
struct Agents(Vec<(String, Vec<Value>)>);

impl Agents {
    /// An agent's rules; a session that names none runs the default one.
    fn rules(&self, agent: Option<&str>) -> Option<&[Value]> {
        match agent {
            Some(agent) => self.0.iter().find(|(id, _)| id == agent),
            None => self.0.first(),
        }
        .map(|(_, rules)| rules.as_slice())
    }
}

impl State {
    /// The rules for a session on `agent` in `mode`, and whether they rest on
    /// the agent's own.
    fn rules(&self, mode: RuntimeMode, agent: Option<&str>) -> (Vec<Value>, bool) {
        match self.agents.as_ref().and_then(|agents| agents.rules(agent)) {
            Some(own) => {
                let mut rules = rules_for(mode, own);
                // Never grant an exception across an agent's own deny.
                if mode != RuntimeMode::Plan
                    && !own.iter().any(|rule| {
                        rule["effect"] == "deny"
                            && rule["action"]
                                .as_str()
                                .is_some_and(|action| matches_action(action, "external_directory"))
                    })
                {
                    rules.extend(self.folders.iter().cloned());
                }
                (rules, true)
            }
            None => (rules_unread(mode), false),
        }
    }
}

impl SessionRules {
    pub(super) fn new(
        http: reqwest::Client,
        base_url: String,
        password: String,
        directory: String,
        events_tx: mpsc::WeakSender<HarnessEvent>,
    ) -> Self {
        Self {
            http,
            base_url,
            password,
            directory,
            events_tx,
            agents_wait: AGENTS_WAIT,
            state: tokio::sync::Mutex::default(),
        }
    }

    pub(super) fn with_project_folders(mut self, dirs: Vec<std::path::PathBuf>) -> Self {
        self.state.get_mut().folders = crate::extra_dirs::opencode_rules(&dirs);
        self
    }

    /// Rules whose thread is already open as `session`, for tests.
    #[cfg(test)]
    pub(super) fn opened(mut self, session: &str, mode: RuntimeMode) -> Self {
        self.agents_wait = Duration::from_millis(300);
        self.state.get_mut().thread = Some(Thread {
            session: session.to_owned(),
            agent: None,
            mode,
        });
        self
    }

    /// Gives the thread's just opened session its rules.
    pub(super) async fn open(&self, session: &str, mode: RuntimeMode) -> Result<(), HarnessError> {
        let mut state = self.state.lock().await;
        let info = self.session(session).await?;
        state.thread = Some(Thread {
            session: session.to_owned(),
            agent: info["agent"].as_str().map(str::to_owned),
            mode,
        });
        self.load(&mut state, self.agents_wait).await;
        self.write_thread(&mut state).await
    }

    /// Moves the thread's session to `mode`, then every subagent's: one
    /// started from then on copies the new rules. `children` names them, and
    /// whether each still runs. Answers how many running ones were missed.
    pub(super) async fn switch(
        &self,
        mode: RuntimeMode,
        children: impl FnOnce() -> Vec<(String, bool)>,
    ) -> Result<usize, HarnessError> {
        let mut state = self.state.lock().await;
        let Some(thread) = state.thread.as_mut() else {
            return Err(HarnessError::Transport {
                harness: KIND,
                message: "opencode session has no server session id".into(),
            });
        };
        let before = std::mem::replace(&mut thread.mode, mode);
        // Only a server that never listed them is waited for. Known ones are
        // current: a change reads them again by itself.
        let wait = match state.agents {
            Some(_) => Duration::ZERO,
            None => self.agents_wait,
        };
        self.load(&mut state, wait).await;
        if let Err(error) = self.write_thread(&mut state).await {
            if let Some(thread) = state.thread.as_mut() {
                thread.mode = before;
            }
            return Err(error);
        }
        let missed = self.write_children(&mut state, children()).await;
        state.unwritten = missed > 0;
        Ok(missed)
    }

    /// Gives a subagent that just started, or changed its agent, the rules of
    /// its own agent.
    pub(super) async fn adopt(&self, child: String) {
        let mut state = self.state.lock().await;
        if state.thread.is_some() && self.write_children(&mut state, vec![(child, true)]).await > 0
        {
            self.notice(
                "A subagent's permission rules could not be set. It runs with this thread's, so \
                 what opencode.json denies that agent alone may not hold.",
            );
        }
    }

    /// Reads the agents again and rewrites every session when they changed.
    ///
    /// Rules that stay unreadable are not kept: what they allow now stands
    /// after a deny the person may just have added, and would undo it.
    pub(super) async fn refresh(&self, children: Vec<(String, bool)>) {
        let mut state = self.state.lock().await;
        if state.thread.is_none() {
            return;
        }
        match self.load(&mut state, self.agents_wait).await {
            Loaded::Unchanged if !state.unwritten => return,
            // They never were read: the rules ask already, and it was said.
            Loaded::Unread if state.agents.is_none() && !state.unwritten => return,
            Loaded::Unread => state.agents = None,
            Loaded::Changed | Loaded::Unchanged => {}
        }
        let written = self.write_thread(&mut state).await;
        if let Err(error) = &written {
            tracing::warn!(
                target: "rein_harness::opencode",
                %error,
                "could not rewrite the permission rules after a config change"
            );
        }
        let missed = self.write_children(&mut state, children).await;
        state.unwritten = missed > 0 || written.is_err();
        if state.unwritten {
            self.notice(
                "OpenCode's permission rules changed, but not every session of this thread could \
                 be given them. Change the access mode to try again.",
            );
        }
    }

    /// Reads the agents' rules, trying again for `wait`; the ones read before
    /// stay when that fails.
    async fn load(&self, state: &mut State, wait: Duration) -> Loaded {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match self.read_agents().await {
                Ok(agents) => {
                    if state.agents.as_ref() == Some(&agents) {
                        return Loaded::Unchanged;
                    }
                    state.agents = Some(agents);
                    return Loaded::Changed;
                }
                Err(reason) if tokio::time::Instant::now() >= deadline => {
                    tracing::warn!(
                        target: "rein_harness::opencode",
                        reason,
                        "could not read opencode's permission rules"
                    );
                    return Loaded::Unread;
                }
                Err(_) => tokio::time::sleep(AGENTS_POLL).await,
            }
        }
    }

    async fn read_agents(&self) -> Result<Agents, String> {
        let plugins = self.list("/api/plugin").await?;
        let configured = plugins
            .iter()
            .any(|plugin| plugin["id"] == CONFIG_AGENTS && plugin["state"]["status"] == "active");
        if !configured {
            return Err("the config's rules are not loaded".into());
        }
        let agents: Vec<(String, Vec<Value>)> = self
            .list("/api/agent")
            .await?
            .iter()
            .filter_map(|agent| {
                Some((
                    agent["id"].as_str()?.to_owned(),
                    agent["permissions"].as_array()?.clone(),
                ))
            })
            .collect();
        if agents.is_empty() {
            return Err("no agent is listed".into());
        }
        Ok(Agents(agents))
    }

    async fn list(&self, path: &str) -> Result<Vec<Value>, String> {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
            .query(&[("location[directory]", self.directory.as_str())])
            .basic_auth("opencode", Some(&self.password))
            .timeout(READ_TIMEOUT)
            .send()
            .await
            .map_err(|error| format!("GET {path} failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("GET {path} answered {}", response.status()));
        }
        let mut value: Value = response
            .json()
            .await
            .map_err(|error| format!("GET {path} returned invalid JSON: {error}"))?;
        match value.get_mut("data").map(Value::take) {
            Some(Value::Array(items)) => Ok(items),
            _ => Err(format!("GET {path} had no data")),
        }
    }

    /// Writes the thread's own session, and says so when the agent's rules
    /// are unknown.
    async fn write_thread(&self, state: &mut State) -> Result<(), HarnessError> {
        let Some(thread) = &state.thread else {
            return Ok(());
        };
        let (rules, known) = state.rules(thread.mode, thread.agent.as_deref());
        let session = thread.session.clone();
        self.put(&session, &rules).await?;
        state.written.insert(session, rules);
        if !known {
            self.notice(match thread_mode(state) {
                Some(RuntimeMode::FullAccess) => {
                    "OpenCode's permission rules could not be read, so Full access is not applied: \
                     this thread asks where your OpenCode config asks."
                }
                _ => {
                    "OpenCode's permission rules could not be read, so this thread asks before \
                     every command, edit and folder outside the project."
                }
            });
        }
        Ok(())
    }

    /// Writes each subagent's session; answers how many running ones failed.
    async fn write_children(&self, state: &mut State, children: Vec<(String, bool)>) -> usize {
        let mut writes = Vec::with_capacity(children.len());
        for (child, _) in &children {
            writes.push(self.write_child(&*state, child));
        }
        let results = futures::future::join_all(writes).await;
        let mut missed = 0;
        for ((child, running), result) in children.into_iter().zip(results) {
            match result {
                Ok(rules) => {
                    state.written.insert(child, rules);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "rein_harness::opencode",
                        %error,
                        child = child.as_str(),
                        running,
                        "could not set a subagent's permission rules"
                    );
                    missed += usize::from(running);
                }
            }
        }
        missed
    }

    /// Gives a subagent's session its agent's rules in the thread's mode, then
    /// what OpenCode itself added for that subagent. Answers the first part.
    async fn write_child(&self, state: &State, child: &str) -> Result<Vec<Value>, HarnessError> {
        let info = self.session(child).await?;
        let mode = thread_mode(state).unwrap_or(RuntimeMode::ApprovalRequired);
        let (rules, _) = state.rules(mode, info["agent"].as_str());
        let current = info["permissions"].as_array().cloned().unwrap_or_default();
        let mut all = rules.clone();
        all.extend(own_additions(&current, state.written.values(), &rules));
        if all != current {
            self.put(child, &all).await?;
        }
        Ok(rules)
    }

    /// One session's record.
    async fn session(&self, session: &str) -> Result<Value, HarnessError> {
        let response = self
            .http
            .get(format!(
                "{}/api/session/{}",
                self.base_url,
                path_segment(session)
            ))
            .basic_auth("opencode", Some(&self.password))
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: KIND,
                message: format!("opencode session lookup failed: {error}"),
            })?;
        let response = ensure_success(response, "session lookup", KIND).await?;
        let mut value: Value = response
            .json()
            .await
            .map_err(|error| HarnessError::Protocol {
                harness: KIND,
                message: format!("opencode session lookup returned invalid JSON: {error}"),
            })?;
        Ok(value.get_mut("data").map(Value::take).unwrap_or_default())
    }

    /// Replaces one session's rules.
    async fn put(&self, session: &str, rules: &[Value]) -> Result<(), HarnessError> {
        let response = self
            .http
            .patch(format!(
                "{}/api/session/{}",
                self.base_url,
                path_segment(session)
            ))
            .basic_auth("opencode", Some(&self.password))
            .timeout(CONTROL_TIMEOUT)
            .json(&json!({ "permissions": rules }))
            .send()
            .await
            .map_err(|error| HarnessError::Transport {
                harness: KIND,
                message: format!("opencode permission setup failed: {error}"),
            })?;
        ensure_success(response, "permission setup", KIND).await?;
        Ok(())
    }

    /// Never waits: the reader may be waiting for the session meanwhile.
    fn notice(&self, message: &str) {
        if let Some(tx) = self.events_tx.upgrade() {
            let _ = tx.try_send(HarnessEvent::Notice {
                message: message.to_owned(),
            });
        }
    }
}

fn thread_mode(state: &State) -> Option<RuntimeMode> {
    state.thread.as_ref().map(|thread| thread.mode)
}

fn rule(action: &str, resource: &str, effect: &str) -> Value {
    json!({ "action": action, "resource": resource, "effect": effect })
}

/// What an asking mode decides for one of the [`PINNED`] actions.
fn pinned_effect(mode: RuntimeMode, action: &str) -> &'static str {
    match (mode, action) {
        (RuntimeMode::AutoAcceptEdits, "edit") => "allow",
        // OpenCode has no plan mode here: the daemon refuses it, so it only
        // needs to stay on the safe side.
        _ => "ask",
    }
}

/// The session rules that give `agent`, an agent's own ordered rules, the
/// answers of `mode`.
///
/// Full access turns each ask into an allow. The asking modes decide the
/// [`PINNED`] actions wherever the agent's rules allow them or ask. A deny
/// stays where it is, so `{"*": deny, "git *": allow}` still lets git
/// through and nothing else.
///
/// The list starts at the first rule the mode changes. OpenCode reads the
/// agent's rules before it, so what comes earlier needs no repeating, and a
/// subagent that still holds a copy keeps more of its own.
fn rules_for(mode: RuntimeMode, agent: &[Value]) -> Vec<Value> {
    // OpenCode asks for what no rule matches.
    let unmatched = rule("*", "*", "ask");
    let covered = agent
        .first()
        .is_some_and(|first| first["action"] == "*" && first["resource"] == "*");
    let mut rules = Vec::new();
    for own in (!covered).then_some(&unmatched).into_iter().chain(agent) {
        let (Some(action), Some(resource), Some(effect)) = (
            own["action"].as_str(),
            own["resource"].as_str(),
            own["effect"].as_str(),
        ) else {
            continue;
        };
        let mut decided = Vec::new();
        // Whether `decided` says all that the rule itself does.
        let mut replaced = false;
        if effect != "deny" {
            if mode == RuntimeMode::FullAccess {
                if effect != "allow" {
                    decided.push(rule(action, resource, "allow"));
                    replaced = true;
                }
            } else {
                decided.extend(
                    PINNED
                        .into_iter()
                        .filter(|pinned| matches_action(action, pinned))
                        .map(|pinned| (pinned, pinned_effect(mode, pinned)))
                        .filter(|(_, wanted)| *wanted != effect)
                        .map(|(pinned, wanted)| rule(pinned, resource, wanted)),
                );
                replaced = !decided.is_empty() && PINNED.contains(&action);
            }
        }
        if !replaced && !rules.is_empty() {
            rules.push(own.clone());
        }
        rules.extend(decided);
    }
    rules
}

/// The session rules while the agent's own are unknown: whatever the mode,
/// nothing the person may have denied is allowed.
fn rules_unread(mode: RuntimeMode) -> Vec<Value> {
    match mode {
        // The agent's rules alone decide.
        RuntimeMode::FullAccess => Vec::new(),
        _ => PINNED.map(|action| rule(action, "*", "ask")).to_vec(),
    }
}

/// What OpenCode added to a subagent's session beyond the rules it copied.
/// A copy starts with rules rein wrote; when it does not (they changed since),
/// only denials are taken over, so nothing it was refused is let through.
fn own_additions<'a>(
    current: &[Value],
    written: impl Iterator<Item = &'a Vec<Value>>,
    next: &[Value],
) -> Vec<Value> {
    let copied = written
        .filter(|rules| !rules.is_empty() && current.starts_with(rules))
        .map(Vec::len)
        .max();
    match copied {
        Some(copied) => current[copied..].to_vec(),
        None => current
            .iter()
            .filter(|rule| rule["effect"] == "deny" && !next.contains(rule))
            .cloned()
            .collect(),
    }
}

/// OpenCode's wildcard match: `*` is any text, `?` one character, and a
/// trailing ` *` may be missing altogether.
fn matches_action(pattern: &str, action: &str) -> bool {
    pattern
        .strip_suffix(" *")
        .is_some_and(|short| glob(short.as_bytes(), action.as_bytes()))
        || glob(pattern.as_bytes(), action.as_bytes())
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    // The last `*` and the text position it was tried up to.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(c) if *c == b'?' || *c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => {
                let Some((at, tried)) = star else {
                    return false;
                };
                star = Some((at, tried + 1));
                p = at + 1;
                t = tried + 1;
            }
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// An agent's rules as OpenCode lists them: its defaults, then `own`.
    pub(crate) fn agent_rules(own: &[(&str, &str, &str)]) -> Vec<Value> {
        [
            ("*", "*", "allow"),
            ("read", "*.env", "ask"),
            ("read", "*.env.example", "allow"),
            ("question", "*", "allow"),
        ]
        .iter()
        .chain(own)
        .map(|(action, resource, effect)| rule(action, resource, effect))
        .collect()
    }

    /// What OpenCode decides: the last match in the agent's rules, then the
    /// session's.
    fn decide(agent: &[Value], session: &[Value], action: &str, resource: &str) -> String {
        agent
            .iter()
            .chain(session)
            .rfind(|rule| {
                matches_action(rule["action"].as_str().unwrap(), action)
                    && matches_action(rule["resource"].as_str().unwrap(), resource)
            })
            .map_or("ask", |rule| rule["effect"].as_str().unwrap())
            .to_owned()
    }

    #[track_caller]
    fn check(mode: RuntimeMode, agent: &[Value], expected: &[(&str, &str, &str)]) {
        let session = rules_for(mode, agent);
        for (action, resource, effect) in expected {
            assert_eq!(
                decide(agent, &session, action, resource),
                *effect,
                "{mode:?}: {action} {resource} with {session:?}"
            );
        }
    }

    #[test]
    fn a_config_without_denies_follows_the_mode() {
        let agent = agent_rules(&[("shell", "*", "ask"), ("webfetch", "*", "ask")]);
        for (mode, expected) in [
            (
                RuntimeMode::FullAccess,
                ["allow", "allow", "allow", "allow"],
            ),
            (RuntimeMode::AutoAcceptEdits, ["ask", "allow", "ask", "ask"]),
            (RuntimeMode::ApprovalRequired, ["ask", "ask", "ask", "ask"]),
            (RuntimeMode::Plan, ["ask", "ask", "ask", "ask"]),
        ] {
            let [shell, edit, folder, fetch] = expected;
            check(
                mode,
                &agent,
                &[
                    ("shell", "ls", shell),
                    ("edit", "src/a.rs", edit),
                    ("external_directory", "/etc/*", folder),
                    ("webfetch", "https://example.com", fetch),
                    ("read", "src/a.rs", "allow"),
                ],
            );
        }
        // An unattended thread never stops on a card.
        check(
            RuntimeMode::FullAccess,
            &agent,
            &[("read", ".env", "allow")],
        );
    }

    #[test]
    fn a_deny_holds_in_every_mode() {
        let agent = agent_rules(&[
            ("edit", "*.lock", "deny"),
            ("shell", "*", "allow"),
            ("shell", "rm *", "deny"),
            ("webfetch", "*", "deny"),
        ]);
        for mode in [
            RuntimeMode::FullAccess,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::ApprovalRequired,
            RuntimeMode::Plan,
        ] {
            check(
                mode,
                &agent,
                &[
                    ("edit", "Cargo.lock", "deny"),
                    ("shell", "rm -rf x", "deny"),
                    ("webfetch", "https://example.com", "deny"),
                ],
            );
        }
    }

    #[test]
    fn an_exception_to_a_deny_follows_the_mode() {
        let agent = agent_rules(&[("shell", "*", "deny"), ("shell", "git *", "allow")]);
        for (mode, git) in [
            (RuntimeMode::FullAccess, "allow"),
            (RuntimeMode::AutoAcceptEdits, "ask"),
            (RuntimeMode::ApprovalRequired, "ask"),
        ] {
            check(
                mode,
                &agent,
                &[("shell", "git status", git), ("shell", "ls", "deny")],
            );
        }
        // A deny of everything with a wildcard exception.
        let agent = agent_rules(&[("*", "*", "deny"), ("e*", "src/*", "allow")]);
        check(
            RuntimeMode::ApprovalRequired,
            &agent,
            &[
                ("edit", "src/a.rs", "ask"),
                ("external_directory", "src/x", "ask"),
                ("execute", "src/x", "allow"),
                ("edit", "docs/a.md", "deny"),
                ("shell", "ls", "deny"),
                ("read", "src/a.rs", "deny"),
            ],
        );
    }

    #[test]
    fn an_agent_without_a_general_rule_is_covered() {
        let agent = [rule("shell", "rm *", "deny")];
        check(
            RuntimeMode::FullAccess,
            &agent,
            &[("read", "a", "allow"), ("shell", "rm x", "deny")],
        );
        check(
            RuntimeMode::AutoAcceptEdits,
            &agent,
            &[("read", "a", "ask"), ("edit", "a", "allow")],
        );
    }

    #[test]
    fn unread_rules_never_allow_more() {
        assert!(rules_unread(RuntimeMode::FullAccess).is_empty());
        for mode in [RuntimeMode::AutoAcceptEdits, RuntimeMode::ApprovalRequired] {
            assert!(
                rules_unread(mode)
                    .iter()
                    .all(|rule| rule["effect"] == "ask")
            );
        }
    }

    #[test]
    fn a_subagent_keeps_what_opencode_added_for_it() {
        let copied = vec![rule("shell", "*", "ask"), rule("webfetch", "*", "deny")];
        let added = rule("agent_output", "*", "allow");
        let current = [copied.clone(), vec![added.clone()]].concat();
        let next = [rule("webfetch", "*", "deny")];
        assert_eq!(
            own_additions(&current, [&copied, &Vec::new()].into_iter(), &next),
            [added]
        );
        // An unknown copy only hands over denials that are new.
        let current = [
            rule("*", "*", "allow"),
            rule("webfetch", "*", "deny"),
            rule("subagent", "*", "deny"),
        ];
        assert_eq!(
            own_additions(&current, [&copied].into_iter(), &next),
            [rule("subagent", "*", "deny")]
        );
    }

    #[test]
    fn actions_match_as_opencode_matches_them() {
        for (pattern, action, expected) in [
            ("*", "edit", true),
            ("e*t", "edit", true),
            ("ed?t", "edit", true),
            ("edit *", "edit", true),
            ("e*x", "edit", false),
            ("edi", "edit", false),
            ("****************************x", "external_directory", false),
        ] {
            assert_eq!(matches_action(pattern, action), expected, "{pattern}");
        }
    }
}
