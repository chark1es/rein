//! The external-context gate and citation tracking (ADR-240).
//!
//! One reader follows the thread manager's event stream. Per thread it keeps
//! only the current turn: whether a tool in it read the web, a browser or an
//! MCP server other than rein's (or a tool it cannot classify), and the
//! `memory_remember` calls the harness reported. It keeps no thread-record
//! state: everything here is rebuilt from the stream and lost on restart,
//! which fails closed (an unknown turn counts as external).
//!
//! A `memory_remember` request can reach the hub before the reader has seen
//! the WebFetch that preceded it. So the gate waits, at most
//! [`EXTERNAL_WAIT`], for the reader to catch up to the request: the harness
//! reports its own call to the tool before making it, so once the reader has
//! seen that call it has seen everything before it. A timeout counts as
//! external (DL-54).
//!
//! Citations: a handle that `memory_search` returned to a thread, named in
//! that thread's completed assistant text, marks the note used today when
//! the turn completes. A handle that was only injected does not count, so
//! injection never refreshes its own recency.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_memory::MemoryStore;
use rein_protocol::{Event, Item, MemoryId, MessageRole, ThreadId, ToolCall, TurnId};
use tokio::sync::{Notify, broadcast};

use crate::journal::WireEvent;

/// The longest a remember waits for the reader to catch up.
pub const EXTERNAL_WAIT: Duration = Duration::from_millis(250);

/// Most threads tracked at once; the least recently seen go first.
const MAX_THREADS: usize = 2048;
/// Most searched handles remembered per thread.
const MAX_SEARCHED: usize = 256;

/// What a tool call says about where its content came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolOrigin {
    /// A local tool (files, shell, edits) or one of rein's own.
    Local,
    /// The web, a browser, or another MCP server.
    External,
    /// Not recognised: counts as external.
    Unknown,
}

fn is_rein_namespace(server: &str) -> bool {
    server == rein_mcp::HUB_SERVER_NAME || server == rein_protocol::legacy::LEGACY_MCP_SERVER_NAME
}

/// Where a lowercased tool name says it lives: `Some((server, tool))` for an
/// MCP spelling, `None` for a harness's built-in tool.
///
/// `mcp__server__tool` (Claude, Codex), `server__tool` (the hub's own
/// names), OpenCode's `<server>_<tool>` for rein's server and a bare
/// `rein_tool`. The tool part keeps any further `__`: the hub publishes its
/// own tools and an upstream server's as `<namespace>__tool`, so Claude and
/// Codex report `mcp__rein__rein__memory_remember` and
/// `mcp__rein__github__list`, and OpenCode (which joins its server name and
/// the tool with one `_`) reports `rein_rein__memory_remember` and
/// `rein_github__list`.
fn mcp_parts(lower: &str) -> Option<(&str, &str)> {
    if let Some(rest) = lower.strip_prefix("mcp__") {
        return Some(rest.split_once("__").unwrap_or((rest, "")));
    }
    // OpenCode's spelling of a hub name, before the generic split: that
    // would read `rein_rein__memory_remember` as server `rein_rein`, which is
    // not rein, and mark every clean OpenCode save external (council
    // re-check N1). `rein__tool` (one `_` then another) is the hub's own
    // name and takes the generic split.
    for namespace in [
        rein_mcp::HUB_SERVER_NAME,
        rein_protocol::legacy::LEGACY_MCP_SERVER_NAME,
    ] {
        if let Some(rest) = lower
            .strip_prefix(namespace)
            .and_then(|rest| rest.strip_prefix('_'))
            .filter(|rest| !rest.starts_with('_') && rest.contains("__"))
        {
            return Some((namespace, rest));
        }
    }
    if let Some(parts) = lower.split_once("__") {
        return Some(parts);
    }
    lower
        .strip_prefix("rein_")
        .filter(|rest| !rest.is_empty())
        .map(|rest| (rein_mcp::HUB_SERVER_NAME, rest))
}

/// rein's own tool a name spells, without its namespace: `None` for another
/// server's tool, an upstream tool the hub forwards (`rein__github__list`)
/// or a built-in.
///
/// A harness connected to the hub sees the hub's qualified names under the
/// hub's server name, so rein's own tool can arrive as
/// `mcp__rein__rein__memory_remember`: the inner `server__tool` is unwrapped
/// once and must name rein too.
fn rein_tool(lower: &str) -> Option<&str> {
    let (server, tool) = mcp_parts(lower)?;
    if !is_rein_namespace(server) {
        return None;
    }
    let tool = match tool.split_once("__") {
        Some((inner, rest)) if is_rein_namespace(inner) && !rest.contains("__") => rest,
        Some(_) => return None,
        None => tool,
    };
    (!tool.is_empty()).then_some(tool)
}

/// Classifies a tool call by its name (every harness's spelling).
pub fn classify(tool: &ToolCall) -> ToolOrigin {
    if tool.is_command == Some(true) {
        return ToolOrigin::Local;
    }
    let name = tool.name.trim();
    let lower = name.to_ascii_lowercase();
    // An MCP tool is local only when it is rein's own: another server, and
    // an upstream server the hub forwards under rein's name, are external.
    if mcp_parts(&lower).is_some() {
        return if rein_tool(&lower).is_some() {
            ToolOrigin::Local
        } else {
            ToolOrigin::External
        };
    }
    let compact: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    const EXTERNAL: &[&str] = &["websearch", "webfetch", "fetch", "search_web", "browse"];
    if EXTERNAL.contains(&compact.as_str())
        || compact.starts_with("web")
        || compact.starts_with("browser")
        || compact.starts_with("playwright")
    {
        return ToolOrigin::External;
    }
    const LOCAL: &[&str] = &[
        "bash",
        "shell",
        "command",
        "commandexecution",
        "read",
        "readfile",
        "write",
        "writefile",
        "edit",
        "multiedit",
        "applypatch",
        "patch",
        "glob",
        "grep",
        "ls",
        "list",
        "search",
        "find",
        // Not `task`/`agent`: a native subagent's own tool calls (its
        // WebFetch) never reach the parent turn, so a launch is not known
        // to be clean and counts as Unknown (DL-54, fail closed).
        "todowrite",
        "todoread",
        "todo",
        "notebookread",
        "notebookedit",
        "exitplanmode",
        "imageview",
        "viewimage",
        "think",
        "killshell",
        "bashoutput",
        "monitor",
        "skill",
        "toolsearch",
        "askuserquestion",
    ];
    if LOCAL.contains(&compact.as_str()) {
        ToolOrigin::Local
    } else {
        ToolOrigin::Unknown
    }
}

/// The memory write tools whose own call the gate syncs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatedTool {
    /// `memory_remember`.
    Remember,
    /// `memory_update`.
    Update,
}

impl GatedTool {
    fn index(self) -> usize {
        match self {
            Self::Remember => 0,
            Self::Update => 1,
        }
    }
}

/// rein's own memory write a harness reported, in any of rein's spellings
/// (or bare, as an ACP title). Another server's `memory_remember` is not
/// rein's: it is classified like any other tool, and does not move the
/// reader's catch-up.
fn gated_call(tool: &ToolCall) -> Option<GatedTool> {
    let lower = tool.name.trim().to_ascii_lowercase();
    let own = match mcp_parts(&lower) {
        Some(_) => rein_tool(&lower)?,
        None => lower.as_str(),
    };
    match own {
        "memory_remember" => Some(GatedTool::Remember),
        "memory_update" => Some(GatedTool::Update),
        _ => None,
    }
}

#[derive(Default)]
struct ThreadTrack {
    /// The turn this track describes.
    turn: Option<TurnId>,
    /// The reader saw the turn start, so it saw every tool in it.
    complete: bool,
    /// The turn ended.
    finished: bool,
    /// A tool in the turn read external content (or could not be classified).
    external: bool,
    /// Remember and update calls the harness reported in this turn, by
    /// tool-call id (indexed by [`GatedTool::index`]).
    calls: [Vec<String>; 2],
    /// How many of each a request has already matched.
    claimed: [usize; 2],
    /// Handles `memory_search` returned to this thread.
    searched: HashMap<String, MemoryId>,
    /// Searched notes cited in this turn's assistant text.
    cited: HashSet<MemoryId>,
    /// When the reader last touched this thread, for eviction.
    seen: u64,
}

#[derive(Default)]
struct State {
    threads: HashMap<ThreadId, ThreadTrack>,
    clock: u64,
}

impl State {
    fn track(&mut self, thread: &ThreadId) -> &mut ThreadTrack {
        self.clock += 1;
        let clock = self.clock;
        if !self.threads.contains_key(thread) && self.threads.len() >= MAX_THREADS {
            if let Some(oldest) = self
                .threads
                .iter()
                .min_by_key(|(_, track)| track.seen)
                .map(|(id, _)| id.clone())
            {
                self.threads.remove(&oldest);
            }
        }
        let track = self.threads.entry(thread.clone()).or_default();
        track.seen = clock;
        track
    }
}

/// Follows the event stream for the gate and for citations.
#[derive(Default)]
pub struct TurnReader {
    state: Mutex<State>,
    progressed: Notify,
}

impl TurnReader {
    /// A reader that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Follows `events` until the sender closes. Cited notes are marked used
    /// in `store` when their turn completes.
    pub async fn run(
        self: Arc<Self>,
        mut events: broadcast::Receiver<impl Clone + std::borrow::Borrow<WireEvent>>,
        store: MemoryStore,
    ) {
        loop {
            match events.recv().await {
                Ok(wire) => {
                    let wire = wire.borrow();
                    if let Some(cited) = self.observe(&wire.thread_id, &wire.event) {
                        let _ = store.touch_used(&cited).await;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => self.lost_events(),
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Events were dropped: no turn in progress is known to be clean.
    pub fn lost_events(&self) {
        let mut state = self.lock();
        for track in state.threads.values_mut() {
            track.complete = false;
        }
        drop(state);
        self.progressed.notify_waiters();
    }

    /// Takes one event. Returns the notes cited in a turn that just ended.
    pub fn observe(&self, thread: &ThreadId, event: &Event) -> Option<Vec<MemoryId>> {
        let mut state = self.lock();
        let mut done = None;
        match event {
            Event::TurnStarted { turn_id, .. } => {
                let track = state.track(thread);
                track.turn = Some(turn_id.clone());
                track.complete = true;
                track.finished = false;
                track.external = false;
                track.calls = Default::default();
                track.claimed = [0; 2];
                track.cited.clear();
            }
            Event::ToolCall {
                turn_id, tool_call, ..
            } => {
                let track = state.track(thread);
                if track.turn.as_ref() != Some(turn_id) {
                    // A turn that started before the reader did.
                    track.turn = Some(turn_id.clone());
                    track.complete = false;
                    track.finished = false;
                    track.external = false;
                    track.calls = Default::default();
                    track.claimed = [0; 2];
                    track.cited.clear();
                }
                if let Some(gated) = gated_call(tool_call) {
                    let calls = &mut track.calls[gated.index()];
                    if !calls.contains(&tool_call.tool_call_id) {
                        calls.push(tool_call.tool_call_id.clone());
                    }
                } else if classify(tool_call) != ToolOrigin::Local {
                    track.external = true;
                }
            }
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        role: MessageRole::Assistant,
                        text,
                        ..
                    },
                ..
            } => {
                let track = state.track(thread);
                if track.turn.as_ref() == Some(turn_id) && !track.searched.is_empty() {
                    let cited = rein_memory::handles::cited(
                        text,
                        track.searched.keys().map(String::as_str),
                    );
                    for handle in cited {
                        if let Some(id) = track.searched.get(&handle).cloned() {
                            track.cited.insert(id);
                        }
                    }
                }
            }
            Event::TurnCompleted { turn_id, .. } => {
                let track = state.track(thread);
                if track.turn.as_ref() == Some(turn_id) {
                    track.finished = true;
                    if !track.cited.is_empty() {
                        let mut cited: Vec<MemoryId> = track.cited.drain().collect();
                        cited.sort();
                        done = Some(cited);
                    }
                }
            }
            _ => return None,
        }
        drop(state);
        self.progressed.notify_waiters();
        done
    }

    /// Remembers the handles `memory_search` returned to `thread`.
    pub fn note_searched(
        &self,
        thread: &ThreadId,
        handles: impl IntoIterator<Item = (String, MemoryId)>,
    ) {
        let mut state = self.lock();
        let track = state.track(thread);
        for (handle, id) in handles {
            if track.searched.len() >= MAX_SEARCHED && !track.searched.contains_key(&handle) {
                if let Some(first) = track.searched.keys().next().cloned() {
                    track.searched.remove(&first);
                }
            }
            track.searched.insert(handle, id);
        }
    }

    /// Whether `turn` of `thread` touched external content so far, waiting
    /// at most `wait` for the reader to catch up to the request (see the
    /// module docs). The reader is caught up once it saw the harness report
    /// this `tool` call (or the turn end).
    ///
    /// A request outside any turn (a background agent after its turn ended,
    /// a `/loop` between turns) cannot be placed in a turn the reader saw
    /// clean, so it counts as external: fail closed (DL-54).
    pub async fn external(
        &self,
        thread: &ThreadId,
        turn: Option<&TurnId>,
        tool: GatedTool,
        wait: Duration,
    ) -> bool {
        let Some(turn) = turn else {
            return true;
        };
        let slot = tool.index();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.progressed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.lock();
                if let Some(track) = state.threads.get_mut(thread)
                    && track.turn.as_ref() == Some(turn)
                {
                    let caught_up = if track.claimed[slot] < track.calls[slot].len() {
                        track.claimed[slot] += 1;
                        true
                    } else {
                        track.finished
                    };
                    if caught_up {
                        return !track.complete || track.external;
                    }
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                // Fail closed: the reader did not catch up in time.
                return true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rein_protocol::ToolCallStatus;

    fn tool(id: &str, name: &str) -> ToolCall {
        ToolCall {
            tool_call_id: id.into(),
            name: name.into(),
            status: ToolCallStatus::Running,
            summary: String::new(),
            input: None,
            is_command: None,
            output: None,
            started_at: Utc::now(),
            completed_at: None,
            stats: None,
            mcp_app: None,
        }
    }

    fn call(thread: &ThreadId, turn: &TurnId, tool: ToolCall) -> Event {
        Event::ToolCall {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            tool_call: tool,
        }
    }

    fn started(thread: &ThreadId, turn: &TurnId) -> Event {
        Event::TurnStarted {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            started_at: Utc::now(),
            harness: None,
        }
    }

    #[test]
    fn tools_are_classified_across_harness_spellings() {
        for name in [
            "WebFetch",
            "WebSearch",
            "web_search",
            "webfetch",
            "browser_navigate",
        ] {
            assert_eq!(classify(&tool("t", name)), ToolOrigin::External, "{name}");
        }
        for name in [
            "mcp__github__create_issue",
            "github__list",
            "mcp__context7__docs",
            // An upstream server the hub forwards under rein's namespace.
            "mcp__rein__github__list",
            "rein__github__list",
            // OpenCode's `<server>_<tool>` for an upstream tool behind rein.
            "rein_github__list",
            "rein_rein__github__list",
            "h4rn_github__list",
        ] {
            assert_eq!(classify(&tool("t", name)), ToolOrigin::External, "{name}");
        }
        // A native subagent's tool calls never reach the parent turn.
        for name in ["Task", "Agent", "task", "agent"] {
            assert_ne!(classify(&tool("t", name)), ToolOrigin::Local, "{name}");
        }
        for name in [
            "Bash",
            "Read",
            "Edit",
            "apply_patch",
            "command",
            "mcp__rein__memory_search",
            "mcp__rein__rein__memory_search",
            "rein__thread_list",
            "rein_memory_get",
            // OpenCode: server `rein`, the hub's qualified name.
            "rein_rein__memory_search",
            "rein_rein__thread_list",
            "h4rn_rein__memory_search",
        ] {
            assert_eq!(classify(&tool("t", name)), ToolOrigin::Local, "{name}");
        }
        assert_eq!(classify(&tool("t", "Frobnicate")), ToolOrigin::Unknown);
    }

    /// rein's own memory writes in every harness's spelling move the
    /// catch-up; another server's and an upstream tool's do not (N1).
    #[test]
    fn gated_calls_are_recognised_in_every_harness_spelling() {
        for (name, gated) in [
            // Claude Code and Codex: `mcp__<server>__<hub name>`.
            ("mcp__rein__rein__memory_remember", GatedTool::Remember),
            ("mcp__rein__rein__memory_update", GatedTool::Update),
            ("mcp__rein__memory_remember", GatedTool::Remember),
            ("mcp__h4rn__rein__memory_remember", GatedTool::Remember),
            // OpenCode: `<server>_<hub name>`.
            ("rein_rein__memory_remember", GatedTool::Remember),
            ("rein_rein__memory_update", GatedTool::Update),
            ("h4rn_rein__memory_update", GatedTool::Update),
            ("Rein_Rein__Memory_Remember", GatedTool::Remember),
            // The hub's own name, OpenCode's bare spelling and an ACP title.
            ("rein__memory_remember", GatedTool::Remember),
            ("rein_memory_update", GatedTool::Update),
            ("memory_remember", GatedTool::Remember),
        ] {
            assert_eq!(gated_call(&tool("x", name)), Some(gated), "{name}");
        }
        for name in [
            "rein_rein__memory_search",
            "rein_other__memory_remember",
            "rein_rein__other__memory_remember",
            "other_rein__memory_remember",
            "mcp__other__memory_remember",
            "mcp__rein__other__memory_remember",
        ] {
            assert_eq!(gated_call(&tool("x", name)), None, "{name}");
        }
    }

    /// OpenCode names rein's tools `rein_rein__…`: a clean turn's remember
    /// is not external, and one after an upstream tool behind rein is (N1).
    #[tokio::test]
    async fn an_opencode_remember_in_a_clean_turn_is_not_external() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_oc");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(&thread, &call(&thread, &turn, tool("t1", "read")));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "rein_rein__memory_search")),
        );
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t3", "rein_rein__memory_remember")),
        );
        assert!(
            !reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await,
            "a clean OpenCode turn saves active"
        );
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t4", "rein_rein__memory_update")),
        );
        assert!(
            !reader
                .external(&thread, Some(&turn), GatedTool::Update, EXTERNAL_WAIT)
                .await
        );

        let turn = TurnId::new("tu_2");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t5", "rein_github__list")),
        );
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t6", "rein_rein__memory_remember")),
        );
        assert!(
            reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await,
            "an upstream tool behind rein is external content"
        );
    }

    #[tokio::test]
    async fn a_web_fetch_journaled_after_the_request_arrives_still_counts() {
        let reader = Arc::new(TurnReader::new());
        let thread = ThreadId::new("th_a");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        let waiting = {
            let reader = Arc::clone(&reader);
            let (thread, turn) = (thread.clone(), turn.clone());
            tokio::spawn(async move {
                reader
                    .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                    .await
            })
        };
        tokio::task::yield_now().await;
        reader.observe(&thread, &call(&thread, &turn, tool("t1", "WebFetch")));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "mcp__rein__memory_remember")),
        );
        assert!(
            waiting.await.unwrap(),
            "the WebFetch before the call counts"
        );
    }

    #[tokio::test]
    async fn a_clean_turn_is_not_external_once_the_reader_saw_the_call() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_b");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(&thread, &call(&thread, &turn, tool("t1", "Read")));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "mcp__rein__memory_remember")),
        );
        assert!(
            !reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await
        );
    }

    #[tokio::test]
    async fn a_reader_that_never_catches_up_counts_as_external() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_c");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        let started_at = std::time::Instant::now();
        assert!(
            reader
                .external(
                    &thread,
                    Some(&turn),
                    GatedTool::Remember,
                    Duration::from_millis(40)
                )
                .await
        );
        assert!(started_at.elapsed() >= Duration::from_millis(40));
        // A turn the reader never saw start is not known to be clean.
        let unseen = TurnId::new("tu_unseen");
        reader.observe(&thread, &call(&thread, &unseen, tool("t9", "Read")));
        reader.observe(
            &thread,
            &call(&thread, &unseen, tool("t10", "rein__memory_remember")),
        );
        assert!(
            reader
                .external(&thread, Some(&unseen), GatedTool::Remember, EXTERNAL_WAIT)
                .await
        );
        // Outside any turn (a background agent, a loop between turns) the
        // request cannot be placed in a clean turn: external.
        assert!(
            reader
                .external(&thread, None, GatedTool::Remember, EXTERNAL_WAIT)
                .await
        );
        assert!(
            reader
                .external(&thread, None, GatedTool::Update, EXTERNAL_WAIT)
                .await
        );
    }

    #[tokio::test]
    async fn an_update_syncs_on_its_own_call_not_a_remember() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_u");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(&thread, &call(&thread, &turn, tool("t1", "Read")));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "mcp__rein__memory_update")),
        );
        assert!(
            !reader
                .external(&thread, Some(&turn), GatedTool::Update, EXTERNAL_WAIT)
                .await,
            "the update call is seen: a clean turn"
        );
        assert!(
            reader
                .external(
                    &thread,
                    Some(&turn),
                    GatedTool::Remember,
                    Duration::from_millis(30)
                )
                .await,
            "no remember call was reported: the wait runs out"
        );
        reader.observe(&thread, &call(&thread, &turn, tool("t3", "WebSearch")));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t4", "mcp__rein__memory_update")),
        );
        assert!(
            reader
                .external(&thread, Some(&turn), GatedTool::Update, EXTERNAL_WAIT)
                .await
        );
    }

    /// A tool forwarded by the hub, or another server's `memory_remember`,
    /// makes the turn external; only rein's own write moves the catch-up.
    #[tokio::test]
    async fn hub_upstream_tools_and_foreign_memory_tools_are_external() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_hub");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t1", "mcp__rein__github__list")),
        );
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "mcp__rein__memory_remember")),
        );
        assert!(
            reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await,
            "an upstream tool behind the hub is external"
        );

        let turn = TurnId::new("tu_2");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t3", "mcp__other__memory_remember")),
        );
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t4", "mcp__rein__memory_remember")),
        );
        assert!(
            reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await,
            "another server's memory tool is external content"
        );

        let turn = TurnId::new("tu_3");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t5", "mcp__other__memory_remember")),
        );
        assert!(
            reader
                .external(
                    &thread,
                    Some(&turn),
                    GatedTool::Remember,
                    Duration::from_millis(30)
                )
                .await,
            "a foreign call does not count as rein's: the wait runs out"
        );
    }

    /// Claude delegates web research to a subagent whose WebFetch never
    /// reaches the parent turn: a remember after the launch is external.
    #[tokio::test]
    async fn a_remember_after_a_subagent_launch_is_external() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_sub");
        let turn = TurnId::new("tu_1");
        reader.observe(&thread, &started(&thread, &turn));
        reader.observe(&thread, &call(&thread, &turn, tool("t1", "Agent")));
        assert_eq!(
            gated_call(&tool("x", "mcp__rein__rein__memory_remember")),
            Some(GatedTool::Remember)
        );
        assert_eq!(gated_call(&tool("x", "mcp__other__memory_remember")), None);
        reader.observe(
            &thread,
            &call(&thread, &turn, tool("t2", "mcp__rein__memory_remember")),
        );
        assert!(
            reader
                .external(&thread, Some(&turn), GatedTool::Remember, EXTERNAL_WAIT)
                .await
        );
    }

    #[test]
    fn only_searched_handles_cited_in_assistant_text_count() {
        let reader = TurnReader::new();
        let thread = ThreadId::new("th_d");
        let turn = TurnId::new("tu_1");
        let searched = MemoryId::new("mem_searched");
        let injected = MemoryId::new("mem_injected");
        let searched_handle = rein_memory::handles::handle(&searched);
        let injected_handle = rein_memory::handles::handle(&injected);
        reader.observe(&thread, &started(&thread, &turn));
        reader.note_searched(&thread, [(searched_handle.clone(), searched.clone())]);
        reader.observe(
            &thread,
            &Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                item: Item::Message {
                    item_id: "i1".into(),
                    role: MessageRole::Assistant,
                    text: format!("Per {searched_handle} and {injected_handle}, use make check."),
                    attachments: Vec::new(),
                },
                at: None,
            },
        );
        let done = reader.observe(
            &thread,
            &Event::TurnCompleted {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                usage: Default::default(),
                status: rein_protocol::TurnStatus::Completed,
                changes: None,
                goal_continues: false,
            },
        );
        assert_eq!(done, Some(vec![searched]));
    }
}
