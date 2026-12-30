//! A scriptable harness used by tests in this crate and downstream.
//!
//! `FakeHarness` does not pretend to speak a vendor protocol. It emits the
//! normalized [`HarnessEvent`] values directly, which is exactly what a
//! projection or lifecycle test needs, and lets a test assert the daemon's
//! response to any event sequence without a child process.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::channel::mpsc::{self, UnboundedSender, unbounded};
use futures::stream::BoxStream;
use futures::{SinkExt, StreamExt};
use rein_protocol::{
    ApprovalDecision, HarnessKind, RewindMethod, SessionRewind, ToolCall, ToolCallStatus,
    TurnStatus, Usage,
};

use crate::{
    Harness, HarnessError, HarnessEvent, HarnessInstall, HarnessSession, InstanceSnapshot,
    LimitSignal, SessionSpec, TransportCloseKind, TransportHealth, UserInput,
};

/// How long a fake's failed native fork waits before it answers.
///
/// A real CLI answers a prompt only after the daemon has accepted and recorded
/// it, so the failure belongs to a settled write; reporting it inside `send`
/// would queue it behind a write the daemon is still recording, and the daemon
/// would rightly hold the completion.
const FORK_FAILURE_REPORT_DELAY: Duration = Duration::from_millis(20);

/// The event producer for one fake session.
///
/// Production sessions read their transport into a bounded queue; a test that
/// wants the same back-pressure opts in with
/// [`FakeHarness::with_bounded_event_queue`]. Then a pump that stops draining
/// blocks the session's own `send`, exactly like a real adapter whose queue
/// filled up.
#[derive(Clone, Debug)]
enum EventSink {
    Unbounded(UnboundedSender<HarnessEvent>),
    Bounded(mpsc::Sender<HarnessEvent>),
}

impl EventSink {
    /// Queues an event without waiting; a full bounded queue drops it.
    ///
    /// Used from paths that cannot await (a sync trait method, a detached
    /// task). Tests that count events use the unbounded sink.
    fn try_send(&self, event: HarnessEvent) {
        match self {
            Self::Unbounded(sender) => {
                let _ = sender.unbounded_send(event);
            }
            Self::Bounded(sender) => {
                let _ = sender.clone().try_send(event);
            }
        }
    }

    /// Queues an event, waiting for room in a bounded queue.
    async fn send(&self, event: HarnessEvent) {
        match self {
            Self::Unbounded(sender) => {
                let _ = sender.unbounded_send(event);
            }
            Self::Bounded(sender) => {
                let _ = sender.clone().send(event).await;
            }
        }
    }

    /// Whether the reader of this stream is gone.
    ///
    /// A detached sender can still hold the channel open after the daemon
    /// fenced the session; this is how that task knows its result is discarded.
    fn is_closed(&self) -> bool {
        match self {
            Self::Unbounded(sender) => sender.is_closed(),
            Self::Bounded(sender) => sender.is_closed(),
        }
    }
}

/// A test-only failure a fake session reports instead of answering a prompt.
#[derive(Clone, Debug)]
enum SendFailure {
    Protocol(String),
    /// An ordinary transport failure. Its text is never parsed for a limit.
    Transport(String),
    /// A definite pre-write refusal, as an adapter reports for a closed writer
    /// it knows never accepted the frame.
    NotSent(String),
    /// A provider limit the adapter parsed itself, with its reset when known.
    RateLimited(LimitSignal),
}

/// A test's handle on the live fake session's event stream.
///
/// A real adapter keeps its event sender alive for as long as the daemon holds
/// the session, so the stream does not end when the agent dies. A test that
/// needs to report a death the way the adapter does (the generic stdout close,
/// then the exit status with the stderr it drained) pushes it through this
/// handle instead of ending the stream. It also carries the session's transport
/// health, so a test can model an agent that exited while its stream stays
/// open.
#[derive(Clone, Debug, Default)]
pub struct EventInjector(Arc<Mutex<Vec<InjectedSession>>>);

#[derive(Clone, Debug)]
struct InjectedSession {
    sink: EventSink,
    health: crate::TransportHealth,
}

impl EventInjector {
    /// Queues one event on the most recently started session's stream.
    pub fn emit(&self, event: HarnessEvent) {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .map(|session| session.sink.clone());
        if let Some(sender) = sender {
            sender.try_send(event);
        }
    }

    /// Queues one event on the most recently started session's stream, waiting
    /// for a bounded queue to have room.
    ///
    /// With a one-slot queue this returns only once the pump has taken the
    /// previous event, which is how a test orders an injected update before a
    /// later step without a wall-clock wait.
    pub async fn send(&self, event: HarnessEvent) {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .map(|session| session.sink.clone());
        if let Some(sender) = sender {
            sender.send(event).await;
        }
    }

    /// Queues one event on the stream of the session started at `session`
    /// (oldest first).
    ///
    /// A test uses this to report the exit of a session whose replacement has
    /// already been started: [`Self::emit`] would target the new one.
    pub fn emit_to(&self, session: usize, event: HarnessEvent) {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session)
            .map(|session| session.sink.clone());
        if let Some(sender) = sender {
            sender.try_send(event);
        }
    }

    /// Marks the most recently started session's transport closed, the way an
    /// agent that exited does, without ending its event stream.
    ///
    /// A test uses this so the daemon classifies the next completion as one on
    /// a closed transport, exactly as a real peer's exit does.
    pub fn close_transport(&self) {
        let health = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .map(|session| session.health.clone());
        if let Some(health) = health {
            health.close_with(crate::TransportCloseKind::Exit);
        }
    }
}

/// One provider turn a fake session ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeTurn {
    /// The provider's own turn id.
    pub turn_id: String,
    /// The prompt that turn carried.
    pub prompt: String,
}

/// The source conversation one native fork copied, as the fake saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeForkCopy {
    /// Session the fork was told to copy, when it named one.
    pub source_session: Option<String>,
    /// Provider turn it was told to stop at, inclusive.
    pub bound_turn: Option<String>,
    /// The prompts its context held after the copy.
    pub context: Vec<String>,
}

/// The provider conversations a fake harness kept, so tests can read back what
/// a native fork really carried.
///
/// A real provider copies its own conversation; the fake records each prompt
/// under the session it ran in, hands a fork the turns through `lastTurnId`
/// when one was named, and reports its own turn ids. That is enough for a
/// daemon test to prove a fork's agent context stops at the chosen turn.
#[derive(Clone, Debug, Default)]
pub struct NativeSessions(Arc<Mutex<NativeSessionState>>);

#[derive(Debug, Default)]
struct NativeSessionState {
    /// Provider session id -> the turns it ran, oldest first.
    conversations: HashMap<String, Vec<NativeTurn>>,
    /// Every native fork this fake was asked to start, in order.
    forks: Vec<NativeForkCopy>,
    /// Turns handed out so far, so ids never repeat.
    turns: usize,
}

impl NativeSessions {
    /// The next provider turn id this fake would report.
    fn next_turn_id(&self) -> String {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.turns += 1;
        format!("provider-turn-{}", state.turns)
    }

    /// Records one prompt under the session that ran it.
    fn record_prompt(&self, session: &str, turn_id: &str, prompt: &str) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .conversations
            .entry(session.to_string())
            .or_default()
            .push(NativeTurn {
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
            });
    }

    /// The turns a fork of `spec` would copy, when it is a native fork.
    fn copy_for_fork(&self, spec: &SessionSpec) -> Option<Vec<NativeTurn>> {
        if !spec.native_fork {
            return None;
        }
        let state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut turns = spec
            .resume_id
            .as_ref()
            .and_then(|session| state.conversations.get(session))
            .cloned()
            .unwrap_or_default();
        if let Some(bound) = spec.native_fork_turn.as_deref() {
            match turns.iter().position(|turn| turn.turn_id == bound) {
                Some(index) => turns.truncate(index + 1),
                // A provider that cannot find the named turn copies nothing.
                None => turns.clear(),
            }
        }
        Some(turns)
    }

    /// Records the copy and seeds the new session's conversation with it.
    fn note_fork(&self, spec: &SessionSpec, session: &str, context: Vec<NativeTurn>) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.forks.push(NativeForkCopy {
            source_session: spec.resume_id.clone(),
            bound_turn: spec.native_fork_turn.clone(),
            context: context.iter().map(|turn| turn.prompt.clone()).collect(),
        });
        state.conversations.insert(session.to_string(), context);
    }

    /// Every native fork this fake started, in order.
    pub fn forks(&self) -> Vec<NativeForkCopy> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .forks
            .clone()
    }

    /// The prompts one provider session holds, oldest first.
    pub fn context(&self, session: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .conversations
            .get(session)
            .map(|turns| turns.iter().map(|turn| turn.prompt.clone()).collect())
            .unwrap_or_default()
    }
}

/// A fake harness adapter.
#[derive(Clone, Debug)]
pub struct FakeHarness {
    kind: HarnessKind,
    install: Option<HarnessInstall>,
    /// What [`Harness::list_models`] answers, shared with [`FakeModels`].
    models: FakeModels,
    /// What [`Harness::read_account_limits`] answers, shared with
    /// [`FakeAccountLimits`].
    account_limits: FakeAccountLimits,
    script: Option<Vec<HarnessEvent>>,
    /// Per-session scripts, consumed in order; the last one repeats.
    session_scripts: Option<Arc<SessionScripts>>,
    /// A test-only pause before a turn's input is answered.
    send_delay: Option<Duration>,
    /// A test-only latch before a turn's input is answered.
    send_gate: Option<Gate>,
    /// Which send [`Self::send_gate`] starts holding, counting from one.
    send_gate_after: usize,
    /// A test-only latch before a write directive's file appears.
    write_gate: Option<Gate>,
    /// A test-only count of prompts the session was asked to write.
    send_count: Option<SendCount>,
    /// A test-only count of messages steered into a running turn.
    steer_count: Option<SteerCount>,
    /// A test-only failure a steer reports instead of being accepted.
    steer_failure: Option<String>,
    /// A test-only refusal a steer reports before touching the transport.
    steer_rejection: Option<String>,
    /// A test-only definite pre-write failure a steer reports.
    steer_not_sent: Option<String>,
    /// A test-only receipt model: steers return pending (ADR-183).
    steer_pending: bool,
    /// A test-only count of interrupts the session received.
    interrupt_count: Option<InterruptCount>,
    /// Cancels still due to fail with a transient error (the session stays
    /// open), so a test can prove a second Stop retries the cancel.
    interrupt_failures: Option<Arc<AtomicUsize>>,
    /// What a cancel does to the running turn.
    interrupt_mode: InterruptMode,
    /// The first session's process id, with the count of sessions handed
    /// one: each later session's id is one more.
    process_ids: Option<(u32, Arc<AtomicUsize>)>,
    /// A test-only latch before a session is returned from `start_session`.
    start_gate: Option<Gate>,
    /// When set with [`Self::start_gate`], only startups from this index on
    /// wait on it (0-based). `None` gates every startup.
    start_gate_after: Option<usize>,
    /// Startups seen so far, so [`Self::start_gate_after`] can count.
    starts_seen: Arc<AtomicUsize>,
    /// A test-only latch before a started session reports `SessionStarted`.
    ///
    /// `start_session` returns first, as a provider that spawns its child and
    /// reads the source afterwards does; the report — and the native copy it
    /// confirms — waits on this latch.
    session_started_gate: Option<Gate>,
    /// When set with [`Self::session_started_gate`], only startups from this
    /// index on wait on it (0-based). `None` gates every startup.
    session_started_gate_after: Option<usize>,
    /// Reports `SessionStarted` only after the daemon writes the fork's first
    /// prompt, the way Claude Code prints its init frame only after the first
    /// user frame.
    ///
    /// A native fork with this set returns from `start_session` with nothing on
    /// its stream: the report — and the copy it confirms — waits for that write,
    /// exactly like the real CLI with stdin open and no prompt.
    session_started_on_first_send: bool,
    /// A test-only message: after the start gate, `start_session` fails.
    start_failure: Option<String>,
    /// A test-only message: a startup asked to resume fails with it, while a
    /// fresh startup succeeds. Models a harness that cannot find the session.
    resume_failure: Option<String>,
    /// A test-only message: a startup asked to resume starts and then dies
    /// before it reports a session, the way a real adapter's bad `--resume`
    /// fails after `start_session` returned `Ok`.
    resume_death: Option<String>,
    /// A test-only message: a startup asked to resume fails with
    /// [`HarnessError::ResumeGone`], the way Codex, ACP and OpenCode refuse a
    /// conversation they no longer have (ADR-200).
    resume_gone: Option<String>,
    /// A test-only message: a startup asked to resume reports
    /// [`HarnessEvent::ResumeGone`] and dies before it reports a session, the
    /// way Claude Code answers a dead `--resume` on stderr.
    resume_gone_after_start: Option<String>,
    /// A test-only message: a startup asked to resume reports its session,
    /// then answers the first prompt with [`HarnessEvent::ResumeGone`] and a
    /// failed result and exits, the way Claude Code's error result does.
    resume_gone_result: Option<String>,
    /// A test-only message: a resumed session answers its first prompt, then
    /// answers the next one with [`HarnessEvent::ResumeGone`] and a failed
    /// result, which no real dead `--resume` does (ADR-200).
    late_resume_gone: Option<String>,
    /// A test-only message: the first prompt any session of this harness gets
    /// is refused with [`HarnessEvent::NativeHistoryRejected`], the way Codex
    /// refuses a thread whose encrypted history it cannot verify.
    history_rejection: Option<(String, Arc<AtomicBool>, TurnStatus)>,
    /// A test-only message: a startup asked to fork a native session starts
    /// and then dies before it reports a new session, the way a provider that
    /// cannot find the source conversation fails after the spawn.
    native_fork_death: Option<String>,
    /// A test-only message: a native fork answers its first prompt with an
    /// error result and then exits, the way `claude --resume <missing>
    /// --fork-session` prints an `is_error` result after the prompt and exits 1.
    native_fork_failure_result: Option<String>,
    /// A native fork that emits its first output without ever reporting
    /// `SessionStarted`, so only that output can confirm the copy.
    text_without_session_started: bool,
    /// What this fake advertises for [`Harness::native_fork_scope`].
    ///
    /// A test picks `None` to model a harness with no native fork at all, or
    /// one of the two scopes to exercise how far its fork reaches.
    native_fork_scope: Option<crate::NativeFork>,
    /// The provider conversations this fake kept, when a test asked for them.
    ///
    /// It is what makes a native fork observable: the fake reports its own turn
    /// ids, records each prompt under the session it ran in, and a fork copies
    /// only the turns through the bound id, exactly as a real provider would.
    native_sessions: Option<NativeSessions>,
    /// How many startups fail before one succeeds; `None` fails every one.
    start_failure_budget: Option<usize>,
    /// Startups attempted so far, so a budget can count down.
    start_attempts: Option<Arc<AtomicUsize>>,
    /// The model of every session this harness actually started.
    session_models: Option<SessionModels>,
    /// An effort list the test imposes on every session's controls.
    session_efforts: Option<SessionEfforts>,
    /// Every startup's resume and fork intent, when a test asked for it.
    session_starts: Option<SessionStarts>,
    /// Every startup's session instructions, when a test asked for them.
    session_instructions: Option<SessionInstructions>,
    /// Every startup's instruction block (ADR-242), when a test asked.
    stable_instructions: Option<StableInstructionsLog>,
    /// Every startup's suggested-prompt gate, when a test asked for them.
    suggestion_gates: Option<SuggestionGates>,
    /// Sessions start without their instructions, as Claude Code does when
    /// its instructions file cannot be written.
    drop_session_instructions: bool,
    /// A non-Claude kind whose sessions take a handed block through a
    /// native channel that replaces the conversation's (ADR-244).
    native_instruction_channel: bool,
    /// The native channel carries the launch block only with the first
    /// turn, as Codex's `additionalContext` does (council A5): sessions
    /// answer `true` from `instruction_channel_staged` and report the
    /// delivery when the first prompt that is not `/compact` is accepted.
    staged_instruction_channel: bool,
    /// Act as a Claude Code new enough for `--system-prompt-snapshot off`
    /// (ADR-243): a start asked for it reports it applied. Off by default,
    /// like an older CLI.
    snapshot_off_supported: bool,
    /// Sessions answer `true` from `compacts_on_overflow`, as Claude Code's
    /// do (ADR-245). Off by default, so a refusal goes to a fresh session.
    compacts_on_overflow: bool,
    /// Every prompt a session was asked to write, when a test asked for it.
    sent_prompts: Option<SentPrompts>,
    native_history: Option<NativeHistory>,
    /// A test-only latch between a `send`'s prompt and its completion.
    completion_gate: Option<Gate>,
    /// Whether the completion gate also holds the session's first send. Off
    /// means only later turns are gated, so thread creation still completes.
    completion_gate_first_send: bool,
    /// A test-only count of sessions this harness has started.
    session_count: Option<SessionCount>,
    /// The settings each session started with, and every live switch applied.
    session_settings: Option<SessionSettings>,
    /// The workflows each session runs, when a test asked for some.
    workflows: Option<FakeWorkflows>,
    /// The MCP endpoint and bearer token each session was started with.
    session_mcp: Option<SessionMcp>,
    /// Model ids the fake session advertises, when a test asks for a catalogue.
    advertised_models: Option<Vec<String>>,
    /// The model a session reports it is running, when a test models an agent
    /// that restored its own model on resume.
    restored_model: Option<String>,
    /// Model ids that mean the agent's own default to the fake session.
    default_models: Vec<String>,
    /// Effects each model offers, so a model switch changes the catalogue.
    model_efforts: Option<BTreeMap<String, Vec<String>>>,
    /// Which models offer a fast tier, when a test asks for a per-model answer.
    model_fast: BTreeMap<String, bool>,
    /// Configured ACP agent ids this fake harness accepts, when a test creates
    /// an ACP thread and later switches it to another configured agent.
    instances: Vec<String>,
    /// Whether a live session accepts in-place setting changes.
    switchable: bool,
    mode_reply_lost: Option<Gate>,
    /// Whether sessions report that a later start resumes them.
    resumable: bool,
    /// A test-only count of sessions this harness shut down.
    shutdown_count: Option<ShutdownCount>,
    /// A test-only switch: prompts after the first `n` fail as a dead transport.
    dead_sends_after: Option<usize>,
    /// Whether a typed limit failure also reports a closed transport, the way
    /// a write into a session whose agent just exited does.
    close_on_limit_failure: bool,
    /// Whether a typed limit failure says that its prompt was never sent.
    limit_unsent: bool,
    /// A test-only switch: prompts after the first `n` fail with this
    /// (possibly untyped) error instead of being answered.
    send_failure_after: Option<(usize, SendFailure)>,
    /// Only the first send past `send_failure_after` fails.
    send_failure_once: bool,
    /// A test-only latch before a session's event stream ends.
    stream_end_gate: Option<Gate>,
    /// A test-only latch before a dead send's trailing `TurnCompleted`.
    trailing_completion_gate: Option<Gate>,
    /// A test-only stderr tail the session reports with its failures.
    stderr: Option<String>,
    /// A test-only count of events a send streams before holding the session
    /// lock until its gate opens.
    streaming_send: Option<(usize, Gate)>,
    /// A test-only diagnostic the session parks on its stream just before a
    /// dead send's transport failure, and the gate that holds that failure.
    diagnostic_before_death: Option<(String, Gate)>,
    /// A test-only capacity for the session's event queue, so a pump that stops
    /// draining blocks the session's own `send`.
    event_queue_capacity: Option<usize>,
    /// Ends every session's event stream right after its handshake.
    immediate_stream_end: bool,
    /// Holds a dead send's failure until the returned gate opens, after the
    /// session has reported the transport death on its stream.
    generic_death_gate: Option<Gate>,
    /// A test's handle on the live session's event stream.
    event_injector: Option<EventInjector>,
    /// The environment its configured ACP agents are launched with, as
    /// configured (references and all): see [`Self::with_agent_env`].
    agent_env: Option<BTreeMap<String, String>>,
    /// How this fake harness says it rewinds provider history.
    rewind_method: RewindMethod,
    /// Every rewind boundary a session was started with, when a test asked.
    rewind_specs: Option<Arc<Mutex<Vec<Option<SessionRewind>>>>>,
    /// The prompt id every tagged send carried, when a test asked.
    tagged_prompts: Option<TaggedPrompts>,
    /// Every approval answer that reached a session, when a test asked.
    approval_answers: Option<ApprovalAnswers>,
    /// Failures the next approval answers return, when a test set some.
    approval_failures: Option<ApprovalFailures>,
}

/// A shared count of prompts a fake session was asked to write.
///
/// A test reads it to prove the daemon did (or did not) dispatch a prompt to
/// the harness, without depending on event timing. It also notifies waiters, so
/// a test can wait for the arrival itself instead of spinning on the count.
#[derive(Clone, Debug, Default)]
pub struct SendCount {
    count: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl SendCount {
    /// How many prompts have reached the fake session so far.
    pub fn get(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Waits until at least `count` prompts have been written.
    pub async fn wait_for(&self, count: usize) {
        loop {
            if self.get() >= count {
                return;
            }
            // Register before re-checking: `note` wakes only waiters that are
            // already registered, so a prompt counted between the load above
            // and this await would otherwise be lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.get() >= count {
                return;
            }
            notified.await;
        }
    }

    /// Counts one more prompt and wakes the waiters.
    fn note(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// A shared count of steers a fake session was asked to deliver.
///
/// Same shape as [`SendCount`], kept separate so a test can say whether a
/// message was written into the running turn or queued for the next one.
#[derive(Clone, Debug, Default)]
pub struct SteerCount {
    count: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
    texts: Arc<std::sync::Mutex<Vec<String>>>,
    ids: Arc<std::sync::Mutex<Vec<String>>>,
}

impl SteerCount {
    /// The id the daemon tagged each steer with, in order (ADR-183).
    pub fn ids(&self) -> Vec<String> {
        self.ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// How many messages have been steered so far.
    pub fn get(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// The text of every steer, in the order the harness received it.
    pub fn texts(&self) -> Vec<String> {
        self.texts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Waits until at least `count` messages have been steered.
    pub async fn wait_for(&self, count: usize) {
        loop {
            if self.get() >= count {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.get() >= count {
                return;
            }
            notified.await;
        }
    }

    /// Counts one more steer and wakes the waiters.
    fn note(&self, text: &str) {
        self.texts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_owned());
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// A shared count of sessions a fake harness has started.
///
/// A test reads it to prove a dead session was replaced by a fresh one. It also
/// notifies waiters, so a test can wait for the start itself instead of spinning
/// on the count.
#[derive(Clone, Debug, Default)]
pub struct SessionCount {
    count: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl SessionCount {
    /// How many sessions the fake harness has started so far.
    pub fn get(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Waits until at least `count` sessions have been started.
    pub async fn wait_for(&self, count: usize) {
        loop {
            if self.get() >= count {
                return;
            }
            // Register before re-checking: `note` wakes only waiters that are
            // already registered, so a session counted between the load above
            // and this await would otherwise be lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.get() >= count {
                return;
            }
            notified.await;
        }
    }

    /// Counts one more session and wakes the waiters.
    fn note(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// A shared count of sessions a fake harness shut down.
///
/// A test reads it to prove a startup that lost its slot discarded the session
/// it made instead of attaching it. It also notifies waiters, so a test can wait
/// for the shutdown itself instead of spinning on the count.
#[derive(Clone, Debug, Default)]
pub struct ShutdownCount {
    count: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl ShutdownCount {
    /// How many sessions the fake harness has shut down so far.
    pub fn get(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Waits until at least `count` sessions have been shut down.
    pub async fn wait_for(&self, count: usize) {
        loop {
            if self.get() >= count {
                return;
            }
            // Register before re-checking: `note` wakes only waiters that are
            // already registered, so a shutdown counted between the load above
            // and this await would otherwise be lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.get() >= count {
                return;
            }
            notified.await;
        }
    }

    /// Counts one more shutdown and wakes the waiters.
    fn note(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// The model every session a fake harness started was asked to run.
///
/// A test reads it to prove a model change superseded an in-flight startup
/// instead of attaching the session that was booting the old model.
#[derive(Clone, Debug, Default)]
pub struct SessionModels(Arc<Mutex<Vec<String>>>);

/// The effort list every session of this harness reports from now on, set by
/// the test, so it can model an agent that changes its options on its own.
#[derive(Clone, Debug, Default)]
pub struct SessionEfforts(Arc<Mutex<(Option<Vec<String>>, u64)>>);

impl SessionEfforts {
    /// Makes every session report `efforts` from its next `controls` call.
    pub fn set(&self, efforts: impl IntoIterator<Item = String>) {
        self.lock().0 = Some(efforts.into_iter().collect());
    }

    /// [`Self::set`], with the controls snapshot reporting `version`, so a test
    /// can hand the daemon an older snapshot after a newer one.
    pub fn set_versioned(&self, efforts: impl IntoIterator<Item = String>, version: u64) {
        *self.lock() = (Some(efforts.into_iter().collect()), version);
    }

    fn get(&self) -> Option<Vec<String>> {
        self.lock().0.clone()
    }

    fn version(&self) -> u64 {
        self.lock().1
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Option<Vec<String>>, u64)> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl SessionModels {
    /// The models of the sessions started so far, in order.
    pub fn get(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// One session startup a test can inspect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartSpec {
    /// The native session the startup asked to resume, when it did.
    pub resume_id: Option<String>,
    /// Whether the startup asked to fork that session.
    pub native_fork: bool,
    /// The provider turn it asked the fork to stop at, when it named one.
    pub native_fork_turn: Option<String>,
    /// Whether the daemon said rein named a level on the resumed conversation.
    pub effort_named: bool,
    /// Whether the daemon said the code there is a stranger's.
    pub foreign: bool,
}

/// The session startups one fake harness saw, in order.
#[derive(Clone, Debug, Default)]
pub struct SessionStarts(Arc<Mutex<Vec<StartSpec>>>);

impl SessionStarts {
    /// Every startup so far, oldest first.
    pub fn get(&self) -> Vec<StartSpec> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// The suggested-prompt gate each startup of one fake harness carried, in
/// order (`None` for a session that never suggests).
#[derive(Clone, Debug, Default)]
pub struct SuggestionGates(Arc<Mutex<Vec<Option<crate::PromptSuggestions>>>>);

impl SuggestionGates {
    /// Every startup's gate so far, oldest first.
    pub fn get(&self) -> Vec<Option<crate::PromptSuggestions>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// The session instructions each startup of one fake harness carried, in
/// order (`None` for a startup without any).
#[derive(Clone, Debug, Default)]
pub struct SessionInstructions(Arc<Mutex<Vec<Option<String>>>>);

impl SessionInstructions {
    /// Every startup so far, oldest first.
    pub fn get(&self) -> Vec<Option<String>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// The instruction block (ADR-242) each startup of one fake harness
/// carried, in order (`None` for a startup without one).
#[derive(Clone, Debug, Default)]
pub struct StableInstructionsLog(Arc<Mutex<Vec<Option<crate::StableInstructions>>>>);

impl StableInstructionsLog {
    /// Every startup so far, oldest first.
    pub fn get(&self) -> Vec<Option<crate::StableInstructions>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Failure to simulate on the first native handoff only.
#[derive(Clone, Copy, Debug)]
pub enum HistoryFailure {
    /// The provider may have committed the history before timing out.
    Injection,
    /// Injection succeeded but the next turn could not start.
    TurnStart,
}

type HistoryItems = Vec<(rein_protocol::MessageRole, String)>;

/// Records each native injection across all sessions of a fake harness.
#[derive(Clone, Debug, Default)]
pub struct NativeHistory {
    calls: Arc<Mutex<Vec<HistoryItems>>>,
    failure: Option<HistoryFailure>,
}

impl NativeHistory {
    /// The historical messages sent on each attempt, in order.
    pub fn get(&self) -> Vec<HistoryItems> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The prompts one fake harness was asked to write, in order.
#[derive(Clone, Debug, Default)]
pub struct SentPrompts(Arc<Mutex<Vec<String>>>);

impl SentPrompts {
    /// Every prompt written so far, oldest first.
    pub fn get(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// One setting change a fake thread went through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingChange {
    /// A session started with these thread settings.
    Started {
        /// Model the session was started on.
        model: String,
        /// Permission mode the session was started on.
        runtime_mode: rein_protocol::RuntimeMode,
        /// Reasoning effort the session was started on.
        reasoning_effort: Option<String>,
        /// Whether the session was asked for the fast tier.
        fast: bool,
    },
    /// The live session was switched to a permission mode.
    Mode(rein_protocol::RuntimeMode),
    /// The live session was switched to a model.
    Model(String),
    /// The live session was switched to an effort (`None` is the default).
    Effort(Option<String>),
    /// The live session was switched on (or off) the fast tier.
    Fast(bool),
}

/// Every setting a fake thread started with, and every live switch it applied.
///
/// A test reads this to prove whether a change reached the live session or was
/// kept for the next start.
#[derive(Clone, Debug, Default)]
pub struct SessionSettings(Arc<Mutex<Vec<SettingChange>>>);

impl SessionSettings {
    /// Every recorded change, in the order the fake saw it.
    pub fn get(&self) -> Vec<SettingChange> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn note(&self, change: SettingChange) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(change);
    }
}

#[derive(Debug, Default)]
struct FakeWorkflowState {
    workflows: Vec<crate::NativeWorkflow>,
    stops: Vec<String>,
    unconfirmed: bool,
}

/// The workflows a fake session runs, and the stops it was asked for.
#[derive(Clone, Debug, Default)]
pub struct FakeWorkflows(Arc<Mutex<FakeWorkflowState>>);

impl FakeWorkflows {
    /// The task ids the session was asked to stop, in order.
    pub fn stops(&self) -> Vec<String> {
        self.lock().stops.clone()
    }

    /// Accepts later stops without ever reporting the workflow ended.
    pub fn leave_stops_unconfirmed(&self) {
        self.lock().unconfirmed = true;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeWorkflowState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One session's MCP injection, as the adapter received it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpInjection {
    /// The endpoint handed to the harness.
    pub endpoint: Option<String>,
    /// The bearer token, when the daemon minted one.
    pub token: Option<String>,
    /// Every environment override the session started with, the token
    /// included, so a test can see what else (a proxy route) rode beside it.
    pub env: std::collections::BTreeMap<String, String>,
}

/// A log of every session's MCP injection.
#[derive(Clone, Debug, Default)]
pub struct SessionMcp(Arc<Mutex<Vec<McpInjection>>>);

impl SessionMcp {
    /// Every injection, in startup order.
    pub fn get(&self) -> Vec<McpInjection> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn note(&self, injection: McpInjection) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(injection);
    }
}

/// A shared count of cancels a fake session was asked to send.
///
/// A test reads it to prove a Stop either dropped the prompt or cancelled one
/// that was already on the wire, never silently both or neither.
#[derive(Clone, Debug, Default)]
pub struct InterruptCount(Arc<AtomicUsize>);

impl InterruptCount {
    /// How many times the fake session's turn was interrupted so far.
    pub fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// A latch a test releases when the daemon should be allowed to proceed.
///
/// The fake harness uses it instead of a sleep, so a test proves an ordering
/// (for example "the request is answered before the adapter accepts input")
/// by the ordering itself rather than by a wall-clock guess.
#[derive(Clone, Debug, Default)]
pub struct Gate {
    released: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl Gate {
    /// A closed gate.
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the gate for every waiter, now and later.
    pub fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Whether the gate is open.
    pub fn is_released(&self) -> bool {
        self.released.load(Ordering::SeqCst)
    }

    /// Waits until the gate opens.
    pub async fn wait(&self) {
        loop {
            if self.is_released() {
                return;
            }
            // Register before re-checking: `release` wakes only waiters that
            // are already registered, so a release between the load above and
            // this await would otherwise be lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_released() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Debug)]
struct SessionScripts {
    next: AtomicUsize,
    scripts: Vec<Vec<HarnessEvent>>,
}

impl SessionScripts {
    /// The next script, repeating the last one once the list is exhausted.
    fn next_script(&self) -> Vec<HarnessEvent> {
        if self.scripts.is_empty() {
            return Vec::new();
        }
        let index = self
            .next
            .fetch_add(1, Ordering::SeqCst)
            .min(self.scripts.len() - 1);
        self.scripts[index].clone()
    }
}

impl Default for FakeHarness {
    fn default() -> Self {
        Self {
            kind: HarnessKind::ClaudeCode,
            account_limits: FakeAccountLimits::default(),
            install: Some(HarnessInstall {
                path: PathBuf::from("/usr/local/bin/fake-harness"),
                version: "0.0.0-fake".into(),
            }),
            script: None,
            session_scripts: None,
            send_delay: None,
            send_gate: None,
            send_gate_after: 1,
            steer_count: None,
            steer_failure: None,
            steer_rejection: None,
            steer_not_sent: None,
            steer_pending: false,
            write_gate: None,
            send_count: None,
            interrupt_count: None,
            interrupt_failures: None,
            interrupt_mode: InterruptMode::Completes,
            process_ids: None,
            start_gate: None,
            start_gate_after: None,
            starts_seen: Arc::new(AtomicUsize::new(0)),
            session_started_gate: None,
            session_started_gate_after: None,
            session_started_on_first_send: false,
            start_failure: None,
            resume_failure: None,
            resume_death: None,
            resume_gone: None,
            resume_gone_after_start: None,
            resume_gone_result: None,
            late_resume_gone: None,
            history_rejection: None,
            native_fork_death: None,
            native_fork_failure_result: None,
            text_without_session_started: false,
            native_fork_scope: Some(crate::NativeFork::LatestOnly),
            native_sessions: None,
            start_failure_budget: None,
            start_attempts: None,
            session_models: None,
            session_starts: None,
            session_instructions: None,
            stable_instructions: None,
            suggestion_gates: None,
            drop_session_instructions: false,
            native_instruction_channel: false,
            staged_instruction_channel: false,
            snapshot_off_supported: false,
            compacts_on_overflow: false,
            sent_prompts: None,
            native_history: None,
            session_settings: None,
            workflows: None,
            session_mcp: None,
            advertised_models: None,
            restored_model: None,
            default_models: Vec::new(),
            model_efforts: None,
            session_efforts: None,
            model_fast: BTreeMap::new(),
            instances: Vec::new(),
            switchable: true,
            mode_reply_lost: None,
            resumable: false,
            completion_gate: None,
            completion_gate_first_send: true,
            session_count: None,
            shutdown_count: None,
            dead_sends_after: None,
            close_on_limit_failure: false,
            limit_unsent: false,
            send_failure_after: None,
            send_failure_once: false,
            stream_end_gate: None,
            trailing_completion_gate: None,
            stderr: None,
            streaming_send: None,
            diagnostic_before_death: None,
            event_queue_capacity: None,
            immediate_stream_end: false,
            generic_death_gate: None,
            event_injector: None,
            agent_env: None,
            rewind_method: RewindMethod::Handoff,
            rewind_specs: None,
            tagged_prompts: None,
            approval_answers: None,
            approval_failures: None,
            models: FakeModels::default(),
        }
    }
}

/// The model list a [`FakeHarness`] reports, adjustable while a test runs.
#[derive(Clone, Debug)]
pub struct FakeModels {
    answer: Arc<Mutex<Result<Vec<rein_protocol::HarnessModel>, String>>>,
    probes: Arc<std::sync::atomic::AtomicUsize>,
    gate: Arc<Mutex<Option<Gate>>>,
}

impl Default for FakeModels {
    fn default() -> Self {
        Self {
            answer: Arc::new(Mutex::new(Ok(vec![rein_protocol::HarnessModel {
                id: "fake-model".into(),
                display_name: Some("Fake model".into()),
                description: Some("Echoes every message".into()),
                is_default: true,
                efforts: vec!["low".into(), "high".into()],
                effort_unsupported: false,
                default_effort: None,
            }]))),
            probes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            gate: Arc::new(Mutex::new(None)),
        }
    }
}

/// Controls what a [`FakeHarness`] answers to
/// [`Harness::read_account_limits`], and counts the reads.
///
/// Until [`Self::set`] is called it answers "unsupported", like an adapter
/// without a limit read.
#[derive(Clone, Debug, Default)]
pub struct FakeAccountLimits {
    answer: Arc<Mutex<Option<Result<rein_protocol::AccountLimit, String>>>>,
    reads: Arc<AtomicUsize>,
    gate: Arc<Mutex<Option<Gate>>>,
    /// While `true`, [`Harness::detect`] blocks, like a CLI that hangs on
    /// `--version`.
    detect_held: Arc<(Mutex<bool>, std::sync::Condvar)>,
    /// How many detections started.
    detects: Arc<AtomicUsize>,
    /// While `true`, [`Harness::detect_install`] answers that `--version`
    /// did not finish in time.
    detect_times_out: Arc<std::sync::atomic::AtomicBool>,
    /// While `true`, [`Harness::detect_install`] answers that the CLI is not
    /// installed (it was uninstalled).
    detect_missing: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeAccountLimits {
    /// Makes later reads answer with `limit`.
    pub fn set(&self, limit: rein_protocol::AccountLimit) {
        *self
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Ok(limit));
    }

    /// Makes later reads fail with `message`.
    pub fn fail(&self, message: impl Into<String>) {
        *self
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Err(message.into()));
    }

    /// Holds later reads until the returned gate is released.
    pub fn hold(&self) -> Gate {
        let gate = Gate::new();
        *self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate.clone());
        gate
    }

    /// How many reads have started.
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Makes detection block until [`Self::release_detect`], like a CLI
    /// that hangs on `--version`.
    pub fn hold_detect(&self) {
        *self
            .detect_held
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
    }

    /// Makes later detections answer that `--version` did not finish in
    /// time (`true`), or answer normally again (`false`).
    pub fn time_out_detect(&self, timed_out: bool) {
        self.detect_times_out
            .store(timed_out, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes later detections answer that the CLI is not installed, as after
    /// an uninstall, or installed again.
    pub fn uninstall(&self, gone: bool) {
        self.detect_missing
            .store(gone, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many detections have started.
    pub fn detects(&self) -> usize {
        self.detects.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Lets every blocked detection finish.
    pub fn release_detect(&self) {
        let (held, released) = &*self.detect_held;
        *held.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
        released.notify_all();
    }

    fn wait_for_detect(&self) {
        let (held, released) = &*self.detect_held;
        let mut held = held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while *held {
            held = released
                .wait(held)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl FakeModels {
    /// Makes later probes answer with `models`.
    pub fn set(&self, models: Vec<rein_protocol::HarnessModel>) {
        *self
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Ok(models);
    }

    /// Makes later probes fail with `message`.
    pub fn fail(&self, message: impl Into<String>) {
        *self
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Err(message.into());
    }

    /// Holds later probes until the returned gate is released.
    pub fn hold(&self) -> Gate {
        let gate = Gate::new();
        *self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate.clone());
        gate
    }

    /// How many probes have started.
    pub fn probes(&self) -> usize {
        self.probes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl FakeHarness {
    /// A detected harness that echoes each message and completes the turn.
    pub fn new() -> Self {
        Self::default()
    }

    /// The handle that controls this harness's model list.
    pub fn models(&self) -> FakeModels {
        self.models.clone()
    }

    /// The handle that controls this harness's account limits.
    pub fn account_limits(&self) -> FakeAccountLimits {
        self.account_limits.clone()
    }

    /// A harness that is not installed.
    pub fn undetected() -> Self {
        Self {
            install: None,
            ..Self::default()
        }
    }

    /// A harness that emits exactly [`events`] after `SessionStarted`.
    ///
    /// The script is replayed once per session.
    pub fn with_events(events: Vec<HarnessEvent>) -> Self {
        Self {
            script: Some(events),
            ..Self::default()
        }
    }

    /// A harness that emits a different script for each new turn.
    ///
    /// The first script runs when the session starts; later scripts run when
    /// the daemon sends another input, so a test can model "first turn hits a
    /// limit, the resumed turn succeeds". The last script repeats.
    pub fn with_session_scripts(scripts: Vec<Vec<HarnessEvent>>) -> Self {
        Self {
            session_scripts: Some(Arc::new(SessionScripts {
                next: AtomicUsize::new(0),
                scripts,
            })),
            ..Self::default()
        }
    }

    /// Overrides the adapter kind.
    pub fn with_kind(mut self, kind: HarnessKind) -> Self {
        self.kind = kind;
        self
    }

    /// Pauses before answering a turn's input (but not the priming send).
    ///
    /// A test uses this to model a slow harness whose first token arrives long
    /// after the request that started the turn.
    pub fn with_send_delay(mut self, delay: Duration) -> Self {
        self.send_delay = Some(delay);
        self
    }

    /// Holds every non-priming `send` until the returned [`Gate`] is released.
    ///
    /// A test uses this to prove that a request is answered before the adapter
    /// accepts the input: the request cannot have waited for a send that the
    /// test has not unblocked yet.
    pub fn with_send_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.send_gate = Some(gate.clone());
        self.send_gate_after = 1;
        (self, gate)
    }

    /// Holds every `send` after the first `sends` until the gate is released.
    ///
    /// A test uses this to block one later prompt in its write while the turns
    /// before it run normally: the daemon's first `send` primes the script, so
    /// a gate after `2` holds the third prompt written to a session.
    pub fn with_send_gate_after(mut self, sends: usize) -> (Self, Gate) {
        let gate = Gate::new();
        self.send_gate = Some(gate.clone());
        self.send_gate_after = sends;
        (self, gate)
    }

    /// Counts every prompt the daemon sends to the returned [`SendCount`].
    ///
    /// A test uses this to prove a turn was stopped before its prompt reached
    /// the harness, independently of event timing.
    pub fn with_send_count(mut self) -> (Self, SendCount) {
        let count = SendCount::default();
        self.send_count = Some(count.clone());
        (self, count)
    }

    /// Counts every message steered into a running turn.
    pub fn with_steer_count(mut self) -> (Self, SteerCount) {
        let count = SteerCount::default();
        self.steer_count = Some(count.clone());
        (self, count)
    }

    /// Makes every steer fail with this test-only transport error.
    ///
    /// A transport failure is unclear: the message may already be on the wire,
    /// so it is the shape a timeout has.
    pub fn with_steer_failure(mut self, message: impl Into<String>) -> Self {
        self.steer_failure = Some(message.into());
        self
    }

    /// Makes every steer refused with this test-only protocol error.
    ///
    /// A refusal is definite: the harness answered without taking the message,
    /// so a queued message may safely stay queued.
    pub fn with_steer_rejection(mut self, message: impl Into<String>) -> Self {
        self.steer_rejection = Some(message.into());
        self
    }

    /// Makes every steer return [`crate::SteerWrite::Pending`], the way
    /// Claude Code and OpenCode answer only later (ADR-183). A test reports
    /// the outcome with an injected [`HarnessEvent::SteerReceipt`] naming the
    /// id from [`SteerCount::ids`].
    pub fn with_pending_steers(mut self) -> Self {
        self.steer_pending = true;
        self
    }

    /// Makes every steer fail as a definite pre-write failure.
    ///
    /// The adapter knows the frame never reached the transport, so the daemon
    /// must put the message back rather than reporting an unknown delivery.
    pub fn with_steer_not_sent(mut self, message: impl Into<String>) -> Self {
        self.steer_not_sent = Some(message.into());
        self
    }

    /// Holds a write directive's file write until the returned [`Gate`] is
    /// released, after the harness has announced the edit.
    ///
    /// A test releases it once it has seen the announced tool call, which the
    /// daemon journals only after it captured the pre-turn snapshot, so the
    /// change set is computed against the file's pre-turn bytes.
    pub fn with_write_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.write_gate = Some(gate.clone());
        (self, gate)
    }

    /// Holds every `start_session` until the returned [`Gate`] is released.
    ///
    /// A test uses this to model a harness that is slow to start, so Stop
    /// arrives while the thread has a turn but no session yet.
    pub fn with_start_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.start_gate = Some(gate.clone());
        (self, gate)
    }

    /// Reports a native fork's session only after the daemon writes its first
    /// prompt.
    ///
    /// Claude Code prints nothing for a natively forked session until the first
    /// user frame arrives, so a fork that waits for `SessionStarted` before it
    /// writes the prompt waits forever. The copy is taken at that write — the
    /// moment the provider really reads the source — and confirmed by the
    /// report that follows it. A [`Self::with_session_started_gate_after`]
    /// latch still holds the report after the write when a test wants to
    /// inspect the window.
    pub fn with_session_started_on_first_send(mut self) -> Self {
        self.session_started_on_first_send = true;
        self
    }

    /// Holds every startup after the first `starts` until the gate is released.
    ///
    /// A test uses this to keep a replacement session from booting while it
    /// arranges the state that startup will find, without also holding the
    /// session the thread already has.
    pub fn with_start_gate_after(mut self, starts: usize) -> (Self, Gate) {
        let gate = Gate::new();
        self.start_gate = Some(gate.clone());
        self.start_gate_after = Some(starts);
        (self, gate)
    }

    /// Holds the `SessionStarted` report of every startup after the first
    /// `starts`, until the gate is released.
    ///
    /// Unlike [`Self::with_start_gate_after`], `start_session` still returns at
    /// once: this models a provider whose child is up before it has read the
    /// source, so the copy is only confirmed when the report arrives. The fake
    /// takes its native copy of the source at that same moment, exactly as such
    /// a provider would.
    pub fn with_session_started_gate_after(mut self, starts: usize) -> (Self, Gate) {
        let gate = Gate::new();
        self.session_started_gate = Some(gate.clone());
        self.session_started_gate_after = Some(starts);
        (self, gate)
    }

    /// Counts every session the daemon starts in the returned [`SessionCount`].
    pub fn with_session_count(mut self) -> (Self, SessionCount) {
        let count = SessionCount::default();
        self.session_count = Some(count.clone());
        (self, count)
    }

    /// Counts every session shutdown in the returned [`ShutdownCount`].
    pub fn with_shutdown_count(mut self) -> (Self, ShutdownCount) {
        let count = ShutdownCount::default();
        self.shutdown_count = Some(count.clone());
        (self, count)
    }

    /// Fails `start_session` with `message` after the start gate opens.
    ///
    /// The gate comes first so a test can order a Stop, a restart or a
    /// shutdown before the failure, which is the race this models.
    pub fn with_start_failure(mut self, message: impl Into<String>) -> Self {
        self.start_failure = Some(message.into());
        self
    }

    /// Fails only the first `start_session` with `message`; later ones succeed.
    ///
    /// A test uses this to prove a failed startup does not strand the turn that
    /// was queued behind it: the retry has to reach a working session.
    pub fn with_start_failure_once(mut self, message: impl Into<String>) -> Self {
        self.start_failure = Some(message.into());
        self.start_failure_budget = Some(1);
        self.start_attempts = Some(Arc::new(AtomicUsize::new(0)));
        self
    }

    /// Fails a startup that asks to resume, while a fresh startup succeeds.
    ///
    /// Models a harness that cannot find the saved session, so the daemon's
    /// fallback to a handoff is what the test observes.
    pub fn with_resume_failure(mut self, message: impl Into<String>) -> Self {
        self.resume_failure = Some(message.into());
        self
    }

    /// Starts a resume, then kills it before it reports a session.
    ///
    /// Models the real Claude Code adapter, whose `start_session` returns `Ok`
    /// once the child is spawned: a bad `--resume` exits afterwards, so the
    /// only report the daemon sees is the transport death.
    pub fn with_resume_death(mut self, message: impl Into<String>) -> Self {
        self.resume_death = Some(message.into());
        self
    }

    /// A startup asked to resume fails with [`HarnessError::ResumeGone`].
    pub fn with_resume_gone(mut self, message: impl Into<String>) -> Self {
        self.resume_gone = Some(message.into());
        self
    }

    /// A startup asked to resume reports [`HarnessEvent::ResumeGone`], then
    /// dies before it reports a session.
    pub fn with_resume_gone_after_start(mut self, message: impl Into<String>) -> Self {
        self.resume_gone_after_start = Some(message.into());
        self
    }

    /// A startup asked to resume reports its session, then answers the first
    /// prompt with [`HarnessEvent::ResumeGone`] and a failed result.
    pub fn with_resume_gone_result(mut self, message: impl Into<String>) -> Self {
        self.resume_gone_result = Some(message.into());
        self
    }

    /// A resumed session answers its first prompt, then reports
    /// [`HarnessEvent::ResumeGone`] and a failed result for the next.
    pub fn with_late_resume_gone(mut self, message: impl Into<String>) -> Self {
        self.late_resume_gone = Some(message.into());
        self
    }

    /// The first prompt this harness gets is refused with
    /// [`HarnessEvent::NativeHistoryRejected`] and a failed turn.
    pub fn with_history_rejection(self, message: impl Into<String>) -> Self {
        self.with_history_rejection_ending(message, TurnStatus::Failed)
    }

    /// Like [`Self::with_history_rejection`], with the refused turn ending
    /// `status` (a person who stopped it sees it interrupted).
    pub fn with_history_rejection_ending(
        mut self,
        message: impl Into<String>,
        status: TurnStatus,
    ) -> Self {
        self.history_rejection = Some((message.into(), Arc::new(AtomicBool::new(false)), status));
        self
    }

    /// Records the model of every session this harness starts.
    pub fn with_session_models(mut self) -> (Self, SessionModels) {
        let models = SessionModels::default();
        self.session_models = Some(models.clone());
        (self, models)
    }

    /// Lets the test change the effort list sessions report, as an agent that
    /// announces new options on its own would.
    pub fn with_session_efforts(mut self) -> (Self, SessionEfforts) {
        let efforts = SessionEfforts::default();
        self.session_efforts = Some(efforts.clone());
        (self, efforts)
    }

    /// Records each startup's resume id and native-fork intent.
    pub fn with_session_starts(mut self) -> (Self, SessionStarts) {
        let starts = SessionStarts::default();
        self.session_starts = Some(starts.clone());
        (self, starts)
    }

    /// Records each startup's suggested-prompt gate (ADR-143).
    pub fn with_suggestion_gates(mut self) -> (Self, SuggestionGates) {
        let gates = SuggestionGates::default();
        self.suggestion_gates = Some(gates.clone());
        (self, gates)
    }

    /// Records each startup's session instructions.
    pub fn with_session_instructions(mut self) -> (Self, SessionInstructions) {
        let log = SessionInstructions::default();
        self.session_instructions = Some(log.clone());
        (self, log)
    }

    /// Records each startup's instruction block (ADR-242).
    pub fn with_stable_instructions(mut self) -> (Self, StableInstructionsLog) {
        let log = StableInstructionsLog::default();
        self.stable_instructions = Some(log.clone());
        (self, log)
    }

    /// Starts every session without its session instructions, reporting
    /// that it did not receive them.
    pub fn with_session_instructions_dropped(mut self) -> Self {
        self.drop_session_instructions = true;
        self
    }

    /// Takes a handed instruction block through a native channel, as the
    /// Codex, OpenCode and Antigravity adapters do (ADR-244): the session
    /// answers `true` from `instruction_channel_applied` and
    /// `instruction_channel_replaces` whenever it was given one.
    pub fn with_native_instruction_channel(mut self) -> Self {
        self.native_instruction_channel = true;
        self
    }

    /// [`Self::with_native_instruction_channel`] whose launch block goes
    /// only with the first turn, as Codex's set does (council A5): each
    /// session reports [`HarnessEvent::InstructionsDelivered`] for it when
    /// its first prompt that is not `/compact` is accepted.
    pub fn with_staged_instruction_channel(mut self) -> Self {
        self.native_instruction_channel = true;
        self.staged_instruction_channel = true;
        self
    }

    /// Acts as a Claude Code that knows `--system-prompt-snapshot off`
    /// (ADR-243), or (`false`) one too old for it.
    pub fn with_snapshot_off_support(mut self, supported: bool) -> Self {
        self.snapshot_off_supported = supported;
        self
    }

    /// Sessions compact in place on a `/compact` prompt, as Claude Code's
    /// do (ADR-245): a context refusal asks for that before a fresh session.
    pub fn with_overflow_compaction(mut self) -> Self {
        self.compacts_on_overflow = true;
        self
    }

    /// Accept native history, optionally failing the first handoff.
    pub fn with_native_history(mut self, failure: Option<HistoryFailure>) -> (Self, NativeHistory) {
        let history = NativeHistory {
            failure,
            ..Default::default()
        };
        self.native_history = Some(history.clone());
        (self, history)
    }

    /// Records every prompt the daemon writes to a session.
    pub fn with_sent_prompts(mut self) -> (Self, SentPrompts) {
        let prompts = SentPrompts::default();
        self.sent_prompts = Some(prompts.clone());
        (self, prompts)
    }

    /// Starts a native fork, then kills it before it reports a session.
    ///
    /// Models a provider that cannot load the source conversation: the
    /// adapter returns `Ok`, and the only report the daemon sees is the death.
    /// A fresh startup (no resume, no fork) still succeeds.
    pub fn with_native_fork_death(mut self, message: impl Into<String>) -> Self {
        self.native_fork_death = Some(message.into());
        self
    }

    /// Has a native fork answer its first prompt with a failed result and exit.
    ///
    /// Models `claude --resume <missing> --fork-session` with stdin open: the
    /// adapter returns `Ok`, then prints an `is_error` result
    /// (`error_during_execution`, no init frame) once the prompt is written, and
    /// exits 1. The fake keeps the real order: the failed completion first,
    /// then the supervisor's non-retryable exit error, then the end of the
    /// stream.
    pub fn with_native_fork_failure_result(mut self, message: impl Into<String>) -> Self {
        self.native_fork_failure_result = Some(message.into());
        self
    }

    /// Has a native fork show its first output without reporting a session.
    ///
    /// Models a provider that never sends an init frame: the copy can only be
    /// confirmed by the first text (or tool call, or plan) it answers with.
    pub fn with_text_without_session_started(mut self) -> Self {
        self.text_without_session_started = true;
        self
    }

    /// A fake whose adapter can fork natively, in the given scope.
    pub fn with_native_fork(mut self, scope: crate::NativeFork) -> Self {
        self.native_fork_scope = Some(scope);
        self
    }

    /// A fake whose adapter cannot fork natively at all.
    pub fn without_native_fork(mut self) -> Self {
        self.native_fork_scope = None;
        self
    }

    /// A fake that reports its provider turn ids and keeps each session's
    /// conversation, so a native fork's context can be read back.
    pub fn with_native_sessions(mut self) -> (Self, NativeSessions) {
        let sessions = NativeSessions::default();
        self.native_sessions = Some(sessions.clone());
        (self, sessions)
    }

    /// Records each session's starting settings and every live switch it
    /// applies.
    pub fn with_session_settings(mut self) -> (Self, SessionSettings) {
        let settings = SessionSettings::default();
        self.session_settings = Some(settings.clone());
        (self, settings)
    }

    /// Runs `workflows` in every session, as Claude Code's `Workflow` tool
    /// does, and lets a test read which were stopped.
    pub fn with_native_workflows(
        mut self,
        workflows: Vec<crate::NativeWorkflow>,
    ) -> (Self, FakeWorkflows) {
        let handle = FakeWorkflows::default();
        handle.lock().workflows = workflows;
        self.workflows = Some(handle.clone());
        (self, handle)
    }

    /// Records the MCP endpoint and token every session is started with.
    ///
    /// The daemon mints a token per harness session and passes it through the
    /// adapter; a test reads this to prove the injection happened and that the
    /// token is bound to the thread (ADR-044).
    pub fn with_mcp_injection(mut self) -> (Self, SessionMcp) {
        let mcp = SessionMcp::default();
        self.session_mcp = Some(mcp.clone());
        (self, mcp)
    }

    /// A mode change applied before its acknowledgement is lost.
    pub fn with_lost_mode_reply(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.mode_reply_lost = Some(gate.clone());
        (self, gate)
    }

    /// A live session that refuses in-place setting changes.
    ///
    /// The daemon must then keep the change for the next session start, which
    /// the settings log proves.
    pub fn with_unswitchable_settings(mut self) -> Self {
        self.switchable = false;
        self
    }

    /// Reports every session as one a later start resumes, as an ACP agent
    /// that can load or resume a session does.
    pub fn with_resumable_sessions(mut self) -> Self {
        self.resumable = true;
        self
    }

    /// Advertises a model catalogue from every fake session.
    ///
    /// A test uses this to prove the daemon validates a model change against
    /// what the live session actually offers.
    pub fn with_advertised_models(mut self, models: impl IntoIterator<Item = String>) -> Self {
        self.advertised_models = Some(models.into_iter().collect());
        self
    }

    /// Says whether one model offers a fast tier, the way Codex's catalogue
    /// answers per model.
    ///
    /// A model the map does not name has an unknown tier (`None`), exactly as
    /// the real Codex adapter reports a model its catalogue does not list.
    pub fn with_model_fast(mut self, model: impl Into<String>, fast: bool) -> Self {
        self.model_fast.insert(model.into(), fast);
        self
    }

    /// Treats `alias` as the agent's own default model.
    ///
    /// A test uses this to prove a non-model change on a thread created on the
    /// alias is not refused as an unknown model. An ACP or Antigravity fake
    /// also answers an in-place switch to the alias with
    /// [`HarnessError::Deferred`], the way the real adapters do: only a fresh
    /// session can start on the agent's default.
    pub fn with_default_model(mut self, alias: impl Into<String>) -> Self {
        self.default_models.push(alias.into());
        self
    }

    /// Reports `model` as the one every session is running.
    ///
    /// A resumed agent keeps the model the conversation was using, which may
    /// not be the id the thread asked for. A test uses this to prove the daemon
    /// shows what the session really runs instead of the stale request.
    pub fn with_restored_model(mut self, model: impl Into<String>) -> Self {
        self.restored_model = Some(model.into());
        self
    }

    /// Gives each model its own reasoning-effort catalogue.
    ///
    /// The fake advertises these model ids, and a live model switch changes the
    /// efforts the session reports, so a test can prove the summary
    /// re-advertises them.
    pub fn with_model_efforts(
        mut self,
        efforts: impl IntoIterator<Item = (String, Vec<String>)>,
    ) -> Self {
        self.model_efforts = Some(efforts.into_iter().collect());
        self
    }

    /// Accepts `id` as a configured ACP agent.
    ///
    /// The daemon refuses an ACP thread that names no configured instance, so a
    /// test that creates one against this fake asks for this id.
    pub fn with_instance(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        if !self.instances.contains(&id) {
            self.instances.push(id);
        }
        self
    }

    /// Configures every ACP agent it accepts with `env`, which the daemon may
    /// resolve before launch (`op://` references). A session launched with
    /// it behaves like an agent that quotes its environment back: a refused
    /// model switch names every value it was started with.
    pub fn with_agent_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.agent_env = Some(env);
        self
    }

    /// Accepts several configured ACP agents, so a switch between two of them
    /// is a real target on one adapter.
    pub fn with_instances(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        for id in ids {
            self = self.with_instance(id);
        }
        self
    }

    /// Ends the session's event stream once the returned gate is released.
    ///
    /// A test uses this to order "the agent exits after this turn" against
    /// something else it does first.
    pub fn with_stream_end_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.stream_end_gate = Some(gate.clone());
        (self, gate)
    }

    /// Emits a trailing `TurnCompleted{Failed}` on a dead send, once the
    /// returned gate is released.
    ///
    /// The real ACP adapter reports both the writer error and, after it, a
    /// failed completion from its stream. A test uses the gate to deliver that
    /// second report after the daemon has already settled the turn.
    pub fn with_trailing_failed_completion(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.trailing_completion_gate = Some(gate.clone());
        (self, gate)
    }

    /// Reports this stderr tail from the session's failures.
    pub fn with_stderr_tail(mut self, tail: impl Into<String>) -> Self {
        self.stderr = Some(tail.into());
        self
    }

    /// Holds a turn's completion until the returned [`Gate`] is released.
    ///
    /// `send` still returns and its prompt still counts, but the synthetic
    /// `TurnCompleted` waits, so a Stop can be ordered after the prompt reached
    /// the harness without racing the completion.
    pub fn with_completion_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.completion_gate = Some(gate.clone());
        self.completion_gate_first_send = true;
        (self, gate)
    }

    /// Like [`Self::with_completion_gate`], but the first send of a session is
    /// not gated, so creating the thread still completes.
    pub fn with_later_completion_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.completion_gate = Some(gate.clone());
        self.completion_gate_first_send = false;
        (self, gate)
    }

    /// Counts every interrupt the daemon sends in the returned [`InterruptCount`].
    pub fn with_interrupt_count(mut self) -> (Self, InterruptCount) {
        let count = InterruptCount::default();
        self.interrupt_count = Some(count.clone());
        (self, count)
    }

    /// Makes the next cancel fail with a transient error, leaving the session
    /// open the way a slow or briefly unavailable harness does.
    ///
    /// A test uses this to prove a Stop the harness did not take is retried by
    /// the next Stop instead of being acknowledged as already stopped.
    pub fn with_interrupt_failure_once(mut self) -> Self {
        self.interrupt_failures = Some(Arc::new(AtomicUsize::new(1)));
        self
    }

    /// Makes every cancel return `Ok` without ending the turn, the way a
    /// wedged adapter acknowledges a Stop it never acts on.
    pub fn with_ignored_interrupt(mut self) -> Self {
        self.interrupt_mode = InterruptMode::Ignored;
        self
    }

    /// Makes every cancel wait forever, the way an adapter stuck on its
    /// transport never answers one.
    pub fn with_hung_interrupt(mut self) -> Self {
        self.interrupt_mode = InterruptMode::Hangs;
        self
    }

    /// Gives each session a process id: `first`, then one more per session.
    pub fn with_process_ids(mut self, first: u32) -> Self {
        self.process_ids = Some((first, Arc::new(AtomicUsize::new(0))));
        self
    }

    /// Lets the first `ok_sends` prompts succeed, then makes every later send
    /// fail as a dead transport whose session reports itself closed.
    ///
    /// A test uses this to model a prompt write that timed out and killed the
    /// transport: the daemon must detach the session and start a fresh one on
    /// the next message.
    pub fn with_dead_transport_after(mut self, ok_sends: usize) -> Self {
        self.dead_sends_after = Some(ok_sends);
        self
    }

    /// Lets the first `ok_sends` prompts succeed, then fails later sends with
    /// the typed limit *and* a transport that reports itself closed.
    ///
    /// A test uses this for a promoted prompt written into a session whose
    /// agent already exited with the reset on stderr: the prompt never reaches
    /// the provider, the write fails on the dead transport, and the limit on
    /// the failure is what must hold the queued turn.
    pub fn with_closed_limit_after(
        mut self,
        ok_sends: usize,
        message: impl Into<String>,
        reset_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        self.close_on_limit_failure = true;
        self.send_failure_after = Some((
            ok_sends,
            SendFailure::RateLimited(LimitSignal {
                message: message.into(),
                reset_at,
            }),
        ));
        self
    }

    /// Makes a typed limit failure say that its prompt was never sent, as an
    /// adapter does when the pipe was already closed.
    pub fn with_limit_unsent(mut self) -> Self {
        self.limit_unsent = true;
        self
    }

    /// Lets the first `ok_sends` prompts succeed, then fails every later send
    /// with an ordinary transport error whose text is `message`.
    ///
    /// A test uses this to prove a write error is not treated as a rate limit
    /// just because its text mentions one.
    pub fn with_send_failure_after(mut self, ok_sends: usize, message: impl Into<String>) -> Self {
        self.send_failure_after = Some((ok_sends, SendFailure::Transport(message.into())));
        self
    }

    /// Refuses subsequent prompts on each session with a provider error.
    pub fn with_protocol_failure_after(
        mut self,
        ok_sends: usize,
        message: impl Into<String>,
    ) -> Self {
        self.send_failure_after = Some((ok_sends, SendFailure::Protocol(message.into())));
        self
    }

    /// Lets the first `ok_sends` prompts succeed, then refuses every later send
    /// with the definite pre-write error `NotSent` and `message`.
    ///
    /// A test uses this for a closed writer the adapter knows never accepted the
    /// frame: unlike a transport failure, the prompt is known not to have
    /// reached the provider, so the daemon may safely try it again.
    pub fn with_send_not_sent_after(mut self, ok_sends: usize, message: impl Into<String>) -> Self {
        self.send_failure_after = Some((ok_sends, SendFailure::NotSent(message.into())));
        self
    }

    /// Lets the first `ok_sends` prompts of a session succeed, refuses the
    /// next one with the definite pre-write error `NotSent`, and lets every
    /// later one succeed again.
    pub fn with_send_not_sent_once_after(
        mut self,
        ok_sends: usize,
        message: impl Into<String>,
    ) -> Self {
        self.send_failure_after = Some((ok_sends, SendFailure::NotSent(message.into())));
        self.send_failure_once = true;
        self
    }

    /// Lets the first `ok_sends` prompts succeed, then fails every later send
    /// with the typed limit signal an adapter parses for itself.
    ///
    /// A test uses this to prove the daemon arms the resume only from the
    /// adapter's parsed limit, under the same ownership check as any failure.
    pub fn with_limit_failure_after(
        mut self,
        ok_sends: usize,
        message: impl Into<String>,
        reset_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        let message = message.into();
        self.send_failure_after = Some((
            ok_sends,
            SendFailure::RateLimited(LimitSignal { reset_at, message }),
        ));
        self
    }

    /// Streams `count` text deltas and a completed turn from `send`, then holds
    /// the send until the returned [`Gate`] is released.
    ///
    /// A test uses this to model a harness whose write does not return until
    /// its own event queue has been drained (Codex's `turn/start` reply comes
    /// after the events it may have queued): the daemon's pump has to apply
    /// every event, including the completion, while `send` still holds the
    /// session lock.
    pub fn with_streaming_send(mut self, count: usize) -> (Self, Gate) {
        let gate = Gate::new();
        self.streaming_send = Some((count, gate.clone()));
        (self, gate)
    }

    /// Parks `message` on the stream before a dead send's transport failure and
    /// holds the send until the returned [`Gate`] is released.
    ///
    /// A test releases the gate once it has seen the diagnostic's row, so the
    /// diagnostic is consumed before the death it precedes. A pump that waited
    /// for the session lock could never publish it while this send holds it.
    pub fn with_buffered_diagnostic(mut self, message: impl Into<String>) -> (Self, Gate) {
        let gate = Gate::new();
        self.diagnostic_before_death = Some((message.into(), gate.clone()));
        (self, gate)
    }

    /// Gives each session a bounded event queue of `capacity` events.
    ///
    /// The daemon's pump must keep draining while a write holds the session
    /// lock: with a bounded queue, a pump that waited for that lock would leave
    /// the queue full and block the write forever.
    pub fn with_bounded_event_queue(mut self, capacity: usize) -> Self {
        self.event_queue_capacity = Some(capacity.max(1));
        self
    }

    /// Ends every session's event stream right after its handshake.
    ///
    /// A test uses this to model an agent that exits immediately: no session
    /// ever accepts a prompt.
    pub fn with_immediate_stream_end(mut self) -> Self {
        self.immediate_stream_end = true;
        self
    }

    /// Reports a dead send's transport death on the stream and holds the send
    /// itself until the returned [`Gate`] is released.
    ///
    /// A test uses this to order the bridge's generic stdout-close notice
    /// before the failure that carries the agent's stderr.
    pub fn with_generic_death_gate(mut self) -> (Self, Gate) {
        let gate = Gate::new();
        self.generic_death_gate = Some(gate.clone());
        (self, gate)
    }

    /// Returns a handle that queues events on the live session's stream.
    ///
    /// A test uses this to report a transport death between turns the way a
    /// real adapter does, while the session (and so its event sender) stays
    /// alive: the stream never ends, so the daemon's row cannot wait for it.
    /// Advertises a native provider rewind.
    pub fn with_native_rewind(mut self) -> Self {
        self.rewind_method = RewindMethod::Native;
        self
    }

    /// Records the rewind boundary every session start was given.
    pub fn with_rewind_specs(mut self) -> (Self, RewindSpecs) {
        let specs = RewindSpecs::default();
        self.rewind_specs = Some(Arc::clone(&specs.0));
        (self, specs)
    }

    /// Records the prompt id every tagged send carried.
    pub fn with_tagged_prompts(mut self) -> (Self, TaggedPrompts) {
        let prompts = TaggedPrompts::default();
        self.tagged_prompts = Some(prompts.clone());
        (self, prompts)
    }

    /// Records every approval answer that reaches a session.
    pub fn with_approval_answers(mut self) -> (Self, ApprovalAnswers) {
        let answers = ApprovalAnswers::default();
        self.approval_answers = Some(answers.clone());
        (self, answers)
    }

    /// Lets the test make the next approval answers fail.
    pub fn with_approval_failures(mut self) -> (Self, ApprovalFailures) {
        let failures = ApprovalFailures::default();
        self.approval_failures = Some(failures.clone());
        (self, failures)
    }

    /// Hands the test a handle on a live session's event stream.
    pub fn with_event_injector(mut self) -> (Self, EventInjector) {
        let injector = EventInjector::default();
        self.event_injector = Some(injector.clone());
        (self, injector)
    }
}

/// The rewind boundaries a fake session was started with, in start order.
#[derive(Clone, Debug, Default)]
pub struct RewindSpecs(Arc<Mutex<Vec<Option<SessionRewind>>>>);

impl RewindSpecs {
    /// Every boundary, oldest start first.
    pub fn get(&self) -> Vec<Option<SessionRewind>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// The prompt ids tagged sends carried, in send order.
#[derive(Clone, Debug, Default)]
pub struct TaggedPrompts(Arc<Mutex<Vec<Option<String>>>>);

impl TaggedPrompts {
    /// Every prompt id, oldest send first.
    pub fn get(&self) -> Vec<Option<String>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// One approval answer a session received: approval id, decision and option.
pub type ApprovalAnswer = (String, ApprovalDecision, Option<String>);

/// The approval answers sessions received.
#[derive(Clone, Debug, Default)]
pub struct ApprovalAnswers(Arc<Mutex<Vec<ApprovalAnswer>>>);

impl ApprovalAnswers {
    /// Every answer, oldest first.
    pub fn get(&self) -> Vec<ApprovalAnswer> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Failures the next approval answers return, oldest first: an answer that
/// finds one queued takes it and reaches nothing.
#[derive(Clone, Debug, Default)]
pub struct ApprovalFailures(Arc<Mutex<std::collections::VecDeque<HarnessError>>>);

impl ApprovalFailures {
    /// Makes the next answer that has no earlier failure queued fail with
    /// `error`.
    pub fn push(&self, error: HarnessError) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(error);
    }

    fn take(&self) -> Option<HarnessError> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }
}

#[async_trait]
impl Harness for FakeHarness {
    fn kind(&self) -> HarnessKind {
        self.kind
    }

    fn detect(&self) -> Option<HarnessInstall> {
        self.account_limits
            .detects
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.account_limits.wait_for_detect();
        self.install.clone()
    }

    fn detect_install(&self) -> crate::Detection {
        let timed_out = self
            .account_limits
            .detect_times_out
            .load(std::sync::atomic::Ordering::SeqCst);
        let missing = self
            .account_limits
            .detect_missing
            .load(std::sync::atomic::Ordering::SeqCst);
        match self.detect() {
            _ if timed_out => crate::Detection::TimedOut,
            _ if missing => crate::Detection::Missing,
            Some(install) => crate::Detection::Installed(install),
            None => crate::Detection::Missing,
        }
    }

    async fn read_account_limits(
        &self,
        _install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        let limits = &self.account_limits;
        let answer = limits
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(answer) = answer else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "account limits".into(),
            });
        };
        limits
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = limits
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        answer.map_err(|message| HarnessError::Transport {
            harness: self.kind,
            message,
        })
    }

    async fn list_models(
        &self,
        _install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        self.models
            .probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = self
            .models
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        self.models
            .answer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .map_err(|message| HarnessError::Transport {
                harness: self.kind,
                message,
            })
    }

    fn native_fork_scope(&self) -> Option<crate::NativeFork> {
        // A test chooses a harness whose native fork it wants to exercise; the
        // fake can model both scopes, including a fork that dies before
        // `SessionStarted`.
        self.native_fork_scope
    }

    fn rewind_method(&self) -> RewindMethod {
        self.rewind_method
    }

    fn has_instance(&self, instance: &str) -> bool {
        self.instances
            .iter()
            .any(|configured| configured == instance)
    }

    fn resolve_instance(&self, instance: &str, _workspace: &Path) -> Option<InstanceSnapshot> {
        let env = self.agent_env.as_ref()?;
        if !self
            .instances
            .iter()
            .any(|configured| configured == instance)
        {
            return None;
        }
        Some(InstanceSnapshot::new(
            format!("fake:{instance}"),
            rein_protocol::AcpAgentSpec {
                id: instance.to_owned(),
                name: instance.to_owned(),
                command: "fake-agent".into(),
                args: Vec::new(),
                env: env.clone(),
                working_dir: rein_protocol::AcpWorkingDir::ThreadWorkspace,
            },
        ))
    }

    async fn start_session_with(
        &self,
        mut spec: SessionSpec,
        snapshot: Option<InstanceSnapshot>,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        // A real adapter launches the snapshot's environment: the fake keeps
        // it on the spec, where its session reads it.
        if let Some(agent) = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.payload::<rein_protocol::AcpAgentSpec>())
        {
            for (key, value) in &agent.env {
                spec.env_overrides.insert(key.clone(), value.clone());
            }
        }
        self.start_session(spec).await
    }

    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        if self.install.is_none() {
            return Err(HarnessError::NotDetected { kind: self.kind });
        }
        if let Some(count) = &self.session_count {
            count.note();
        }
        if let Some(specs) = &self.rewind_specs {
            specs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(spec.rewind.clone());
        }
        if let Some(models) = &self.session_models {
            models
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(spec.model.clone());
        }
        if let Some(mcp) = &self.session_mcp {
            mcp.note(McpInjection {
                endpoint: spec.mcp_endpoint.clone(),
                token: spec.env_overrides.get(crate::ENV_MCP_AUTH_TOKEN).cloned(),
                env: spec.env_overrides.clone(),
            });
        }
        if let Some(log) = &self.session_instructions {
            log.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(if self.drop_session_instructions {
                    None
                } else {
                    spec.session_instructions.clone()
                });
        }
        if let Some(log) = &self.stable_instructions {
            log.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(if self.drop_session_instructions {
                    None
                } else {
                    spec.stable_instructions.clone()
                });
        }
        if let Some(gates) = &self.suggestion_gates {
            gates
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(spec.prompt_suggestions.clone());
        }
        if let Some(starts) = &self.session_starts {
            starts
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(StartSpec {
                    resume_id: spec.resume_id.clone(),
                    native_fork: spec.native_fork,
                    native_fork_turn: spec.native_fork_turn.clone(),
                    effort_named: spec.effort_named,
                    foreign: spec.foreign,
                });
        }
        if let Some(settings) = &self.session_settings {
            settings.note(SettingChange::Started {
                model: spec.model.clone(),
                runtime_mode: spec.runtime_mode,
                reasoning_effort: spec.reasoning_effort.clone(),
                fast: spec.fast,
            });
        }
        let starts_seen = self.starts_seen.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.start_gate
            && self
                .start_gate_after
                .is_none_or(|after| starts_seen >= after)
        {
            gate.wait().await;
        }
        if let Some(message) = &self.start_failure {
            let fail = match (self.start_attempts.as_ref(), self.start_failure_budget) {
                (Some(attempts), Some(budget)) => attempts.fetch_add(1, Ordering::SeqCst) < budget,
                _ => true,
            };
            if fail {
                return Err(HarnessError::Transport {
                    harness: self.kind,
                    message: message.clone(),
                });
            }
        }
        if let Some(message) = &self.resume_failure
            && spec.resume_id.is_some()
        {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: message.clone(),
            });
        }
        if let Some(message) = &self.resume_gone
            && spec.resume_id.is_some()
        {
            return Err(HarnessError::ResumeGone {
                harness: self.kind,
                message: message.clone(),
            });
        }
        let (sender, receiver): (EventSink, BoxStream<'static, HarnessEvent>) =
            match self.event_queue_capacity {
                Some(capacity) => {
                    let (sender, receiver) = mpsc::channel(capacity);
                    (EventSink::Bounded(sender), receiver.boxed())
                }
                None => {
                    let (sender, receiver) = unbounded();
                    (EventSink::Unbounded(sender), receiver.boxed())
                }
            };
        // A native fork starts a new conversation, so it never reuses the
        // source's session id; a plain resume keeps it, as the real adapters do.
        let session_id = if spec.native_fork {
            format!("fake-fork-{}", uuid_like(&spec.workspace))
        } else {
            spec.resume_id
                .clone()
                .unwrap_or_else(|| format!("fake-{}", uuid_like(&spec.workspace)))
        };
        let dies_on_start = self
            .native_fork_death
            .as_ref()
            .filter(|_| spec.native_fork)
            .or_else(|| {
                self.resume_death
                    .as_ref()
                    .filter(|_| spec.resume_id.is_some())
            })
            .cloned();
        let started_gate = self.session_started_gate.as_ref().filter(|_| {
            self.session_started_gate_after
                .is_none_or(|after| starts_seen >= after)
        });
        let mut deferred_fork = None;
        let mut deferred_fork_failure = None;
        let deferred_resume_gone = self
            .resume_gone_result
            .clone()
            .filter(|_| spec.resume_id.is_some() && !spec.native_fork);
        let late_resume_gone = self
            .late_resume_gone
            .clone()
            .filter(|_| spec.resume_id.is_some() && !spec.native_fork);
        let mut output_gate = None;
        let gone_on_start = self
            .resume_gone_after_start
            .as_ref()
            .filter(|_| spec.resume_id.is_some() && dies_on_start.is_none());
        if let Some(message) = gone_on_start {
            // The CLI said the conversation is gone, then exited before it
            // reported a session.
            sender
                .send(HarnessEvent::ResumeGone {
                    message: message.clone(),
                })
                .await;
            sender
                .send(HarnessEvent::TransportClosed {
                    message: format!("claude exited with exit status: 1: {message}"),
                    retryable: false,
                    kind: TransportCloseKind::Exit,
                    reset_at: None,
                })
                .await;
        } else if let Some(message) = &dies_on_start {
            // The adapter returned `Ok` and the agent then exited before it
            // reported a session. Its stream carries only that death and then
            // ends, exactly like a child that failed to resume.
            sender
                .send(HarnessEvent::TransportClosed {
                    message: message.clone(),
                    retryable: true,
                    kind: TransportCloseKind::Exit,
                    reset_at: None,
                })
                .await;
        } else if self.text_without_session_started && spec.native_fork {
            // The provider never reports its session, so only the first output
            // can confirm the copy. Nothing is sent at start; the prompt's
            // echo follows it exactly like any other turn.
        } else if let Some(message) = &self.native_fork_failure_result
            && spec.native_fork
        {
            // The fork could not load the source: the provider answers the
            // prompt with an error result and exits, without a session report.
            deferred_fork_failure = Some(message.clone());
        } else if self.session_started_on_first_send && spec.native_fork {
            // The provider has not read the source yet because it has not
            // received the fork's prompt: Claude Code prints nothing until the
            // first user frame. The copy is taken when that write arrives, and
            // the report that confirms it follows (after a test's latch, when
            // one is set).
            deferred_fork = Some((spec.clone(), session_id.clone(), started_gate.cloned()));
        } else if let Some(gate) = started_gate {
            // The child is up, but the provider has not read the source yet.
            // The copy is taken when the report is about to be sent; a report
            // whose stream is already gone (the daemon fenced this session)
            // confirms nothing and records no copy. Nothing it is asked to run
            // can show output before that report either.
            output_gate = Some(gate.clone());
            let gate = gate.clone();
            let sender = sender.clone();
            let sessions = self.native_sessions.clone();
            let spec = spec.clone();
            let reported_id = session_id.clone();
            tokio::spawn(async move {
                gate.wait().await;
                if sender.is_closed() {
                    // The daemon fenced this session, so this copy is never
                    // used and nothing about it is recorded.
                    return;
                }
                let context = sessions
                    .as_ref()
                    .and_then(|sessions| sessions.copy_for_fork(&spec));
                sender
                    .send(HarnessEvent::SessionStarted {
                        session_id: reported_id.clone(),
                    })
                    .await;
                if let (Some(sessions), Some(context)) = (&sessions, context) {
                    sessions.note_fork(&spec, &reported_id, context);
                }
            });
        } else {
            // A native fork copies the source conversation through the turn it
            // was bound to, exactly as a provider would.
            let native_fork_context = self
                .native_sessions
                .as_ref()
                .and_then(|sessions| sessions.copy_for_fork(&spec));
            sender
                .send(HarnessEvent::SessionStarted {
                    session_id: session_id.clone(),
                })
                .await;
            if let (Some(sessions), Some(context)) = (&self.native_sessions, native_fork_context) {
                sessions.note_fork(&spec, &session_id, context);
            }
        }
        let health = TransportHealth::new();
        if let Some(injector) = &self.event_injector {
            injector
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(InjectedSession {
                    sink: sender.clone(),
                    health: health.clone(),
                });
        }

        let session_scripts = self.session_scripts.clone();
        let primed = session_scripts.is_some();
        // A per-session script answers the turn the daemon's first `send`
        // starts, so it plays from that send, never before it: a real
        // harness does not finish a turn it was not yet given (a turn that
        // ended before its prompt was written is not written at all, and the
        // next send would then take this script's place). A fixed script is
        // a complete fixture and plays at once.
        let primed_script = match &session_scripts {
            Some(scripts) if dies_on_start.is_none() => scripts.next_script(),
            _ => Vec::new(),
        };
        if session_scripts.is_none()
            && dies_on_start.is_none()
            && let Some(script) = &self.script
        {
            for event in script {
                sender.send(event.clone()).await;
            }
        }

        // A test can slow the echo turn down so a UI e2e has time to cancel a
        // live child. Normal daemon builds never set this.
        let env_delay = std::env::var("REIN_FAKE_HARNESS_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or_default();
        let delay = self.send_delay.unwrap_or(env_delay);

        let names_session = !(self.text_without_session_started && spec.native_fork);
        // Like the real adapters: only a Claude Code session has a channel
        // for instructions (ADR-242); every other kind answers `false` and
        // gets them in a user message.
        let native_channel = self.native_instruction_channel
            && self.kind != HarnessKind::ClaudeCode
            && spec.stable_instructions.is_some();
        let instructions_applied = native_channel
            || (self.kind == HarnessKind::ClaudeCode
                && (spec.session_instructions.is_some() || spec.stable_instructions.is_some())
                && !self.drop_session_instructions);
        let snapshot_off = self.kind == HarnessKind::ClaudeCode
            && self.snapshot_off_supported
            && !self.drop_session_instructions
            && spec
                .env_overrides
                .contains_key(crate::ENV_SYSTEM_PROMPT_SNAPSHOT_OFF);
        let staged_set = (native_channel && self.staged_instruction_channel)
            .then(|| {
                spec.stable_instructions
                    .as_ref()
                    .map(|block| block.fp.clone())
            })
            .flatten();
        Ok(Box::new(FakeSession {
            instructions_applied,
            channel_replaces: native_channel,
            channel_staged: staged_set.is_some(),
            staged_set,
            snapshot_off,
            compacts_on_overflow: self.compacts_on_overflow,
            kind: self.kind,
            workspace: spec.workspace,
            session_id,
            names_session,
            sender: if dies_on_start.is_some() {
                None
            } else {
                Some(Arc::new(sender))
            },
            receiver: Some(receiver),
            script: self.script.clone(),
            session_scripts,
            settings: self.session_settings.clone(),
            workflows: self.workflows.clone(),
            advertised_models: self.advertised_models.clone(),
            restored_model: self.restored_model.clone(),
            default_models: self.default_models.clone(),
            model_efforts: self.model_efforts.clone(),
            session_efforts: self.session_efforts.clone(),
            model_fast: self.model_fast.clone(),
            current_model: spec.model.clone(),
            switchable: self.switchable,
            mode_reply_lost: self.mode_reply_lost.clone(),
            resumable: self.resumable,
            primed,
            primed_script,
            delay,
            send_gate: self
                .send_gate
                .clone()
                .map(|gate| (self.send_gate_after, gate)),
            send_count: self.send_count.clone(),
            sent_prompts: self.sent_prompts.clone(),
            native_history: self.native_history.clone(),
            reject_after_history: false,
            steer_count: self.steer_count.clone(),
            steer_failure: self.steer_failure.clone(),
            steer_rejection: self.steer_rejection.clone(),
            steer_not_sent: self.steer_not_sent.clone(),
            steer_pending: self.steer_pending,
            interrupt_count: self.interrupt_count.clone(),
            interrupt_failures: self.interrupt_failures.clone(),
            interrupt_mode: self.interrupt_mode,
            process_id: self.process_ids.as_ref().map(|(first, handed)| {
                let index = handed.fetch_add(1, Ordering::SeqCst);
                first + u32::try_from(index).unwrap_or(u32::MAX - first)
            }),
            dead_sends_after: self.dead_sends_after,
            close_on_limit_failure: self.close_on_limit_failure,
            limit_unsent: self.limit_unsent,
            send_failure_after: self.send_failure_after.clone(),
            send_failure_once: self.send_failure_once,
            sends: 0,
            has_answered: false,
            write_gate: self.write_gate.clone(),
            completion_gate: self.completion_gate.clone(),
            completion_gate_first_send: self.completion_gate_first_send,
            interrupted: Arc::new(AtomicUsize::new(0)),
            sent: Arc::new(AtomicUsize::new(0)),
            shutdown_count: self.shutdown_count.clone(),
            stream_end_gate: self.stream_end_gate.clone(),
            trailing_completion_gate: self.trailing_completion_gate.clone(),
            stderr: self.stderr.clone().unwrap_or_default(),
            closed: false,
            health,
            streaming_send: self.streaming_send.clone(),
            diagnostic_before_death: self.diagnostic_before_death.clone(),
            immediate_stream_end: self.immediate_stream_end,
            generic_death_gate: self.generic_death_gate.clone(),
            tagged_prompts: self.tagged_prompts.clone(),
            approval_answers: self.approval_answers.clone(),
            approval_failures: self.approval_failures.clone(),
            native_sessions: self.native_sessions.clone(),
            deferred_fork,
            deferred_fork_failure,
            deferred_resume_gone,
            late_resume_gone,
            history_rejection: self.history_rejection.clone(),
            output_gate,
            echoed_env: self.agent_env.as_ref().map(|configured| {
                configured
                    .keys()
                    .filter_map(|key| spec.env_overrides.get(key))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
        }))
    }
}

/// The session returned by [`FakeHarness`].
pub struct FakeSession {
    reject_after_history: bool,
    /// Whether the session received its session instructions.
    instructions_applied: bool,
    /// Whether its channel replaced what the conversation held.
    channel_replaces: bool,
    /// Whether its channel carries the launch block with the first turn.
    channel_staged: bool,
    /// The launch block's fingerprint until a turn carried it.
    staged_set: Option<String>,
    snapshot_off: bool,
    compacts_on_overflow: bool,
    kind: HarnessKind,
    workspace: PathBuf,
    /// The id this session reported, so the daemon can tag provider boundaries
    /// with the session that recorded them.
    session_id: String,
    /// Whether the session ever names itself. A native fork in the
    /// "text without `SessionStarted`" mode models a provider that never
    /// reports its session, so its accessor answers `None` too.
    names_session: bool,
    /// The stream's producer. `None` (or dropped) ends the stream after the
    /// events already queued.
    sender: Option<Arc<EventSink>>,
    receiver: Option<BoxStream<'static, HarnessEvent>>,
    script: Option<Vec<HarnessEvent>>,
    session_scripts: Option<Arc<SessionScripts>>,
    /// Where setting changes are recorded, when a test asked for them.
    settings: Option<SessionSettings>,
    /// The workflows this session runs, when a test asked for some.
    workflows: Option<FakeWorkflows>,
    /// Model ids this session advertises, when a test asked for a catalogue.
    advertised_models: Option<Vec<String>>,
    /// The model the agent restored on resume, when a test asked for one.
    restored_model: Option<String>,
    /// Model ids that mean the agent's own default to this session.
    default_models: Vec<String>,
    /// Efforts each model offers, when a test asked for per-model catalogues.
    model_efforts: Option<BTreeMap<String, Vec<String>>>,
    /// An effort list the test imposed, overriding the catalogue above.
    session_efforts: Option<SessionEfforts>,
    /// Which models offer a fast tier, when a test asked for one.
    model_fast: BTreeMap<String, bool>,
    /// The model this session runs, so its effort catalogue can follow it.
    current_model: String,
    /// Whether this session accepts in-place setting changes.
    switchable: bool,
    mode_reply_lost: Option<Gate>,
    /// Whether this session reports that a later start resumes it.
    resumable: bool,
    /// The daemon's first `send` is the input that starts the scripted turn.
    primed: bool,
    /// The first per-session script, played by that first `send`.
    primed_script: Vec<HarnessEvent>,
    /// Env-gated pause before an echo turn, for cancel-flow e2e tests.
    delay: Duration,
    /// A test-controlled latch on a turn's input, from this send on.
    send_gate: Option<(usize, Gate)>,
    /// A shared count of prompts this session was asked to write.
    send_count: Option<SendCount>,
    /// Every prompt this session was asked to write, when a test asked for it.
    sent_prompts: Option<SentPrompts>,
    native_history: Option<NativeHistory>,
    /// A shared count of messages steered into the running turn.
    steer_count: Option<SteerCount>,
    /// A test-only failure a steer reports.
    steer_failure: Option<String>,
    /// A test-only refusal a steer reports.
    steer_rejection: Option<String>,
    /// A test-only definite pre-write failure a steer reports.
    steer_not_sent: Option<String>,
    /// A test-only receipt model: steers return pending (ADR-183).
    steer_pending: bool,
    /// A shared count of cancels this session received.
    interrupt_count: Option<InterruptCount>,
    /// Cancels still due to fail with a transient error.
    interrupt_failures: Option<Arc<AtomicUsize>>,
    /// What a cancel does to the running turn.
    interrupt_mode: InterruptMode,
    /// The process id this session reports.
    process_id: Option<u32>,
    /// Sends after this many fail as a dead transport and close the session.
    dead_sends_after: Option<usize>,
    /// Whether a typed limit failure also reports a closed transport.
    close_on_limit_failure: bool,
    /// Whether a typed limit failure says that its prompt was never sent.
    limit_unsent: bool,
    /// Sends after this many fail with this test-only failure.
    send_failure_after: Option<(usize, SendFailure)>,
    /// Only the first send past `send_failure_after` fails.
    send_failure_once: bool,
    /// Prompts this session has been asked to write.
    sends: usize,
    /// Whether this session has already answered one send, so the gate only
    /// holds later turns and not the one that creates the thread.
    has_answered: bool,
    /// A test-controlled latch on a write directive's file write.
    write_gate: Option<Gate>,
    /// A test-controlled latch between the prompt and its completion.
    completion_gate: Option<Gate>,
    /// Whether that gate also holds the session's first send.
    completion_gate_first_send: bool,
    /// The send whose turn a Stop last ended (0 for none), so that turn's
    /// gated completion does not publish a second end. A later turn's
    /// completion still publishes.
    interrupted: Arc<AtomicUsize>,
    /// How many sends this session took, shared with its interrupt handle.
    sent: Arc<AtomicUsize>,
    /// A shared count of shutdowns this session reported.
    shutdown_count: Option<ShutdownCount>,
    /// A test-controlled latch before the stream ends.
    stream_end_gate: Option<Gate>,
    /// A test-controlled latch before a dead send's trailing completion.
    trailing_completion_gate: Option<Gate>,
    /// The stderr tail this session reports.
    stderr: String,
    closed: bool,
    /// The lock-free death flag the daemon's pump reads without this session's
    /// lock.
    health: TransportHealth,
    /// A test-only count of events a send streams before waiting on its gate.
    streaming_send: Option<(usize, Gate)>,
    /// A test-only diagnostic parked on the stream before a dead send's
    /// transport failure, and the gate that holds that failure.
    diagnostic_before_death: Option<(String, Gate)>,
    /// Ends this session's event stream right after its handshake.
    immediate_stream_end: bool,
    /// Holds a dead send's failure until this gate opens.
    generic_death_gate: Option<Gate>,
    /// Where tagged prompt ids are recorded, when a test asked for them.
    tagged_prompts: Option<TaggedPrompts>,
    /// Where approval answers are recorded, when a test asked for them.
    approval_answers: Option<ApprovalAnswers>,
    /// Failures the next approval answers return, when a test set some.
    approval_failures: Option<ApprovalFailures>,
    /// The provider conversations this fake kept, when a test asked for them.
    native_sessions: Option<NativeSessions>,
    /// A native fork's copy and session id, reported when the first prompt
    /// arrives, and the latch that holds that report when a test set one.
    deferred_fork: Option<(SessionSpec, String, Option<Gate>)>,
    /// A native fork's first prompt fails with this message, after which the
    /// session's stream ends as its process exits.
    deferred_fork_failure: Option<String>,
    /// A resumed session's first prompt is answered with the conversation
    /// gone and a failed result, after which its stream ends.
    deferred_resume_gone: Option<String>,
    /// A resumed session's second prompt is answered that way instead.
    late_resume_gone: Option<String>,
    /// The harness-wide history rejection, and whether a prompt spent it.
    history_rejection: Option<(String, Arc<AtomicBool>, TurnStatus)>,
    /// Holds a turn's output until the startup's session report goes out.
    ///
    /// A provider that has not reported the session it is preparing cannot show
    /// that turn's output: the report is what lets the turn run. Only set by
    /// [`FakeHarness::with_session_started_gate_after`], where the report is
    /// deliberately late.
    output_gate: Option<Gate>,
    /// The agent environment values it was launched with, quoted back in a
    /// refused model switch (see [`FakeHarness::with_agent_env`]).
    echoed_env: Option<String>,
}

/// What a fake session's cancel does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptMode {
    /// Ends the turn as interrupted.
    Completes,
    /// Returns `Ok` and leaves the turn running.
    Ignored,
    /// Never returns.
    Hangs,
}

#[async_trait]
impl HarnessSession for FakeSession {
    fn steer_mode(&self) -> rein_protocol::SteerMode {
        if self.kind == HarnessKind::ClaudeCode && self.steer_count.is_none() {
            rein_protocol::SteerMode::None
        } else {
            crate::capabilities(self.kind).steer
        }
    }
    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn inject_history(
        &mut self,
        items: &[(rein_protocol::MessageRole, String)],
    ) -> Result<bool, HarnessError> {
        let Some(history) = &self.native_history else {
            return Ok(false);
        };
        let mut calls = history.calls.lock().unwrap_or_else(|e| e.into_inner());
        calls.push(items.to_vec());
        if calls.len() == 1 {
            match history.failure {
                Some(HistoryFailure::Injection) => {
                    return Err(HarnessError::Transport {
                        harness: self.kind,
                        message: "history injection timed out".into(),
                    });
                }
                Some(HistoryFailure::TurnStart) => self.reject_after_history = true,
                None => {}
            }
        }
        Ok(true)
    }

    fn process_id(&self) -> Option<u32> {
        self.process_id
    }

    fn instruction_channel_applied(&self) -> bool {
        self.instructions_applied
    }

    fn instruction_channel_replaces(&self) -> bool {
        self.channel_replaces
    }

    fn instruction_channel_staged(&self) -> bool {
        self.channel_staged
    }

    fn system_prompt_snapshot_off(&self) -> bool {
        self.snapshot_off
    }

    async fn stop_native_subagent(&mut self, task_id: &str) -> Result<(), HarnessError> {
        let Some(workflows) = &self.workflows else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "stopping one of the harness's own subagents".into(),
            });
        };
        let mut state = workflows.lock();
        state.stops.push(task_id.to_owned());
        if !state.unconfirmed {
            for workflow in &mut state.workflows {
                if workflow.task_id == task_id {
                    workflow.status = rein_protocol::NativeSubagentStatus::Stopped;
                }
            }
        }
        Ok(())
    }

    fn native_workflows(&self) -> Option<Vec<crate::NativeWorkflow>> {
        self.workflows
            .as_ref()
            .map(|workflows| workflows.lock().workflows.clone())
    }

    fn compacts_on_overflow(&self) -> bool {
        self.compacts_on_overflow
    }

    fn session_id(&self) -> Option<String> {
        self.names_session.then(|| self.session_id.clone())
    }

    fn controls(&self) -> Option<crate::SessionControls> {
        // The fake advertises its harness kind's catalogue, so a test can ask
        // for the same modes, efforts and fast tier the real adapter offers.
        // It switches all of them in place unless the test asked otherwise.
        let base = crate::thread_controls(self.kind);
        let models = self.advertised_models.clone().or_else(|| {
            self.model_efforts
                .as_ref()
                .map(|efforts| efforts.keys().cloned().collect())
        });
        let efforts = self
            .session_efforts
            .as_ref()
            .and_then(SessionEfforts::get)
            .or_else(|| {
                self.model_efforts
                    .as_ref()
                    .and_then(|efforts| efforts.get(&self.current_model).cloned())
            })
            .unwrap_or(base.efforts);
        Some(crate::SessionControls {
            modes: base.modes,
            models,
            // The fake runs the model it was started with; a test can ask for
            // an agent-restored one to model a resumed session.
            current_model: self.restored_model.clone(),
            default_models: self.default_models.clone(),
            efforts,
            fast: self.model_fast.get(&self.current_model).copied(),
            // The test configured a per-model catalogue, so the session can
            // answer for every model it names, not only the one it runs.
            fast_by_model: self.model_fast.clone(),
            switch_mode: self.switchable,
            switch_model: self.switchable,
            switch_effort: self.switchable,
            switch_fast: self.switchable,
            version: self
                .session_efforts
                .as_ref()
                .map_or(0, SessionEfforts::version),
            resumes: self.resumable,
        })
    }

    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        if self.closed {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        if let Some(message) = &self.steer_failure {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: message.clone(),
            });
        }
        if let Some(message) = &self.steer_rejection {
            return Err(HarnessError::Protocol {
                harness: self.kind,
                message: message.clone(),
            });
        }
        if let Some(message) = &self.steer_not_sent {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: message.clone(),
            });
        }
        if let Some(count) = &self.steer_count {
            count.note(&input.text);
        }
        Ok(())
    }

    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        let pending = self.steer_pending;
        if pending && let Some(count) = &self.steer_count {
            count
                .ids
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(steer_id.to_owned());
        }
        self.steer(input).await?;
        Ok(if pending {
            crate::SteerWrite::Pending
        } else {
            crate::SteerWrite::Delivered
        })
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        if std::mem::take(&mut self.reject_after_history) {
            return Err(HarnessError::Protocol {
                harness: self.kind,
                message: "turn/start failed".into(),
            });
        }
        if self.closed {
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        // A provider that needs the first user frame before it does anything
        // reads the source and reports its forked session now. The report (and
        // the copy it confirms) lands before this send's own events, exactly as
        // the real CLI's init frame does.
        if let Some((spec, session_id, gate)) = self.deferred_fork.take() {
            let context = self
                .native_sessions
                .as_ref()
                .and_then(|sessions| sessions.copy_for_fork(&spec));
            if let Some(gate) = gate {
                gate.wait().await;
            }
            self.emit(HarnessEvent::SessionStarted {
                session_id: session_id.clone(),
            });
            if let (Some(sessions), Some(context)) = (&self.native_sessions, context) {
                sessions.note_fork(&spec, &session_id, context);
            }
        }
        if let Some(message) = self.deferred_fork_failure.take() {
            // The prompt reached a provider that could not open the source:
            // it answers with an error result and exits 1, without ever
            // reporting a session. The real order is the result frame's failed
            // completion, then the supervisor's exit report, then the end of
            // the stream, and it arrives after the daemon has accepted the
            // prompt (the CLI answers, it does not answer inside the write).
            // Emitting it from here would land it behind a write the daemon is
            // still recording, so the completion would be held and the later
            // error would carry the death instead. The task below keeps the
            // stream open until both reports are out.
            let sender = self.sender.take();
            self.closed = true;
            tokio::spawn(async move {
                tokio::time::sleep(FORK_FAILURE_REPORT_DELAY).await;
                if let Some(sender) = sender {
                    sender
                        .send(HarnessEvent::TurnCompleted {
                            status: TurnStatus::Failed,
                            usage: Usage::default(),
                        })
                        .await;
                    sender
                        .send(HarnessEvent::Error {
                            message,
                            retryable: false,
                        })
                        .await;
                }
                // Dropping the last sender ends the process's stream.
            });
            return Ok(());
        }
        let late = if self.has_answered {
            self.late_resume_gone.take()
        } else {
            None
        };
        if let Some(message) = self.deferred_resume_gone.take().or(late) {
            // Like the fork failure above: the answer arrives after the daemon
            // accepted the prompt, and the process exits behind it.
            let sender = self.sender.take();
            self.closed = true;
            tokio::spawn(async move {
                tokio::time::sleep(FORK_FAILURE_REPORT_DELAY).await;
                if let Some(sender) = sender {
                    sender
                        .send(HarnessEvent::ResumeGone {
                            message: message.clone(),
                        })
                        .await;
                    sender
                        .send(HarnessEvent::Error {
                            message,
                            retryable: true,
                        })
                        .await;
                    sender
                        .send(HarnessEvent::TurnCompleted {
                            status: TurnStatus::Failed,
                            usage: Usage::default(),
                        })
                        .await;
                }
            });
            return Ok(());
        }
        if let Some((message, spent, status)) = &self.history_rejection
            && !spent.swap(true, Ordering::SeqCst)
        {
            let status = *status;
            self.emit(HarnessEvent::NativeHistoryRejected {
                message: message.clone(),
            });
            self.emit(HarnessEvent::Error {
                message: message.clone(),
                retryable: true,
            });
            self.emit(HarnessEvent::TurnCompleted {
                status,
                usage: Usage::default(),
            });
            return Ok(());
        }
        self.sends += 1;
        self.sent.store(self.sends, Ordering::SeqCst);
        if let Some(sessions) = &self.native_sessions {
            // The provider names its turn before it does anything with the
            // prompt, so the daemon records the id with this turn.
            let turn_id = sessions.next_turn_id();
            sessions.record_prompt(&self.session_id, &turn_id, &input.text);
            self.emit(HarnessEvent::NativeTurnId { turn_id });
        }
        if let Some(count) = &self.send_count {
            count.note();
        }
        if let Some(prompts) = &self.sent_prompts {
            prompts
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(input.text.clone());
        }

        // The first send starts the thread; a test gates later turns so a
        // request that must not wait for the adapter stays observable. The gate
        // comes before the dead-transport switch, so a test can queue a
        // follow-up behind a write that then fails.
        let first_send = !self.has_answered;
        self.has_answered = true;
        let gate_completion =
            self.completion_gate.is_some() && (self.completion_gate_first_send || !first_send);
        if let Some((count, gate)) = self.streaming_send.clone() {
            // The write does not return until the daemon's pump has applied
            // every event it streamed, so a pump that waits for this session's
            // lock can never see the completion that ends the turn. With a
            // bounded event queue the streamed events also back-pressure: a
            // pump that stopped draining would leave this write blocked.
            let sender = self.sender.clone();
            if let Some(sender) = sender {
                for _ in 0..count {
                    sender
                        .send(HarnessEvent::TextDelta { text: "x".into() })
                        .await;
                }
                sender
                    .send(HarnessEvent::TurnCompleted {
                        status: TurnStatus::Completed,
                        usage: usage_for(&input.text),
                    })
                    .await;
            }
            gate.wait().await;
            return Ok(());
        }
        if let Some((after, gate)) = &self.send_gate
            && self.sends > *after
        {
            gate.wait().await;
        }

        if let Some((after, failure)) = self.send_failure_after.clone()
            && (self.sends > after && (!self.send_failure_once || self.sends == after + 1))
        {
            if self.close_on_limit_failure && matches!(failure, SendFailure::RateLimited(_)) {
                self.closed = true;
                self.health.close();
            }
            return Err(match failure {
                SendFailure::Protocol(message) => HarnessError::Protocol {
                    harness: self.kind,
                    message,
                },
                SendFailure::Transport(message) => HarnessError::Transport {
                    harness: self.kind,
                    message,
                },
                SendFailure::NotSent(message) => HarnessError::NotSent {
                    harness: self.kind,
                    message,
                },
                SendFailure::RateLimited(limit) => {
                    let message = limit.message.clone();
                    HarnessError::RateLimited {
                        harness: self.kind,
                        message,
                        limit,
                        unsent: self.limit_unsent,
                    }
                }
            });
        }

        // The turn was accepted: a staged launch set went with it, unless it
        // is a `/compact`, which carries none (Codex's compaction turn). A
        // write that kills the transport below was not accepted.
        if crate::compact_command(&input.text).is_none()
            && self
                .dead_sends_after
                .is_none_or(|limit| self.sends <= limit)
            && let Some(fp) = self.staged_set.take()
        {
            self.emit(HarnessEvent::InstructionsDelivered {
                fp,
                via: crate::InstructionsVia::Channel,
            });
        }

        if let Some(limit) = self.dead_sends_after
            && self.sends > limit
        {
            // A write that failed mid-frame kills the transport; report it as
            // closed so the daemon detaches this session. A real adapter reports
            // the transport failure on its own stream, so the fake does too,
            // tagged as the transport death it is.
            self.closed = true;
            self.health.close();
            if let Some((message, gate)) = self.diagnostic_before_death.clone() {
                // The writer is already dead, and this diagnostic was buffered
                // before that: the daemon consumes it after the transport is
                // closed, exactly the order that used to let a diagnostic take
                // the transport failure's row. The send holds the session until
                // the test has seen this row.
                self.emit(HarnessEvent::Error {
                    message,
                    retryable: false,
                });
                gate.wait().await;
            }
            self.emit(HarnessEvent::TransportClosed {
                message: "the harness transport closed".into(),
                retryable: false,
                kind: TransportCloseKind::Write,
                reset_at: None,
            });
            if let Some(gate) = self.generic_death_gate.clone() {
                // The bridge's generic stdout-close notice is already on the
                // stream; the failure that carries the stderr waits until the
                // test has seen that notice consumed.
                gate.wait().await;
            }
            if let Some(gate) = self.trailing_completion_gate.clone() {
                let sender = self.sender.clone();
                tokio::spawn(async move {
                    gate.wait().await;
                    send_opt(
                        &sender,
                        HarnessEvent::TurnCompleted {
                            status: TurnStatus::Failed,
                            usage: Usage::default(),
                        },
                    );
                });
            }
            // The failure a dead write reports carries the agent's stderr, the
            // way the ACP prompt task appends its client's stderr tail.
            let message = if self.stderr.trim().is_empty() {
                "the harness transport closed".to_owned()
            } else {
                format!("the harness transport closed\n{}", self.stderr.trim())
            };
            return Err(HarnessError::Transport {
                harness: self.kind,
                message,
            });
        }

        // The priming send plays the first script; it is not a turn whose
        // latency a test is modelling.
        if !self.primed && !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }

        if let Some(scripts) = &self.session_scripts {
            if self.primed {
                self.primed = false;
                for event in std::mem::take(&mut self.primed_script) {
                    self.emit(event);
                }
                return Ok(());
            }
            for event in scripts.next_script() {
                self.emit(event);
            }
            return Ok(());
        }

        if self.script.is_some() {
            // A scripted session is a complete fixture; `send` is accepted
            // (the harness contract allows it) but does not replay the script.
            return Ok(());
        }

        // Test convention: a user message may carry one write directive,
        // `[[write:relative/path]]<content>`, so daemon end-to-end tests can
        // produce a real working-tree change without a vendor harness.
        if let Some((path, _content)) = parse_write_directive(&input.text) {
            // Announce the edit first. The write itself runs on its own task
            // after a short pause: `send` returns immediately, which lets the
            // daemon's pump observe the running tool call and snapshot the
            // pre-turn bytes before the file exists. Writing inline here would
            // race that snapshot because the daemon holds the thread lock for
            // the whole `send` call.
            let now = chrono::Utc::now();
            let tool_call_id = format!("fake-edit-{now}");
            self.emit(HarnessEvent::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: tool_call_id.clone(),
                    name: "Edit".into(),
                    status: ToolCallStatus::Running,
                    summary: path.to_owned(),
                    input: Some(serde_json::json!({ "path": path })),
                    output: None,
                    started_at: now,
                    completed_at: None,
                    stats: None,
                    is_command: None,
                    mcp_app: None,
                },
            });
            let sender = self.sender.clone();
            let workspace = self.workspace.clone();
            let usage = usage_for(&input.text);
            let text = input.text;
            let write_gate = self.write_gate.clone();
            tokio::spawn(async move {
                match write_gate {
                    // The test releases this once the announced edit is
                    // journaled, which is after the pre-turn snapshot.
                    Some(gate) => gate.wait().await,
                    None => tokio::time::sleep(std::time::Duration::from_millis(400)).await,
                }
                if let Some((written, stats)) = apply_write_directive(&workspace, &text) {
                    send_opt(
                        &sender,
                        HarnessEvent::ToolCall {
                            tool_call: ToolCall {
                                tool_call_id,
                                name: "Edit".into(),
                                status: ToolCallStatus::Completed,
                                summary: written.clone(),
                                input: None,
                                output: Some(format!("wrote {written}")),
                                started_at: now,
                                completed_at: Some(chrono::Utc::now()),
                                stats: Some(stats),
                                is_command: None,
                                mcp_app: None,
                            },
                        },
                    );
                    send_opt(
                        &sender,
                        HarnessEvent::TextDelta {
                            text: format!("wrote {written}"),
                        },
                    );
                }
                send_opt(
                    &sender,
                    HarnessEvent::TextDelta {
                        text: format!("echo: {text}"),
                    },
                );
                send_opt(
                    &sender,
                    HarnessEvent::Usage {
                        usage: usage.clone(),
                    },
                );
                send_opt(
                    &sender,
                    HarnessEvent::TurnCompleted {
                        status: TurnStatus::Completed,
                        usage,
                    },
                );
            });
            return Ok(());
        }

        if let Some(gate) = self.output_gate.take() {
            // The provider has not reported the session it is preparing, so it
            // cannot show this turn's output yet: that report comes first.
            let sender = self.sender.clone();
            let text = input.text;
            tokio::spawn(async move {
                gate.wait().await;
                let usage = usage_for(&text);
                send_opt(
                    &sender,
                    HarnessEvent::TextDelta {
                        text: format!("echo: {text}"),
                    },
                );
                send_opt(
                    &sender,
                    HarnessEvent::Usage {
                        usage: usage.clone(),
                    },
                );
                send_opt(
                    &sender,
                    HarnessEvent::TurnCompleted {
                        status: TurnStatus::Completed,
                        usage,
                    },
                );
            });
            return Ok(());
        }

        self.emit(HarnessEvent::TextDelta {
            text: format!("echo: {}", input.text),
        });
        // Deterministic, plausible numbers so the UI's token, cost and
        // throughput surfaces have something real to render in e2e tests.
        let usage = usage_for(&input.text);
        self.emit(HarnessEvent::Usage {
            usage: usage.clone(),
        });
        // One request: its prompt and reply are the whole context. The window
        // is a round figure so the context meter has something to fill.
        self.emit(HarnessEvent::ContextUsage {
            used_tokens: usage.total_tokens(),
            window: Some(FAKE_CONTEXT_WINDOW),
            source: crate::ContextSource::Request,
        });
        // Tests opt into a limit with a prompt marker; the reset delay comes
        // from the environment so a test can keep the countdown on screen.
        if input.text.contains("[rein-limit]") {
            let reset_ms = std::env::var("REIN_FAKE_LIMIT_MS")
                .ok()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(60_000);
            self.emit(HarnessEvent::LimitHit {
                reset_at: Some(
                    chrono::Utc::now() + chrono::Duration::milliseconds(reset_ms.max(1)),
                ),
                auto_resume: true,
            });
        }
        self.complete(
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage,
            },
            gate_completion,
        );
        Ok(())
    }

    async fn send_tagged(
        &mut self,
        input: UserInput,
        prompt_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        if let Some(prompts) = &self.tagged_prompts {
            prompts
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(prompt_id.map(str::to_owned));
        }
        self.send(input).await
    }

    fn provider_turn(&self) -> crate::ProviderTurn {
        match self.kind {
            HarnessKind::Codex => crate::ProviderTurn {
                turn_id: Some(format!("provider-turn-{}", self.sends)),
                last_message_id: None,
            },
            _ => crate::ProviderTurn {
                turn_id: None,
                last_message_id: (self.sends > 1)
                    .then(|| format!("provider-message-{}", self.sends - 1)),
            },
        }
    }

    fn interrupt_handle(&self) -> Option<crate::InterruptHandle> {
        let kind = self.kind;
        let interrupt_mode = self.interrupt_mode;
        let sender = self.sender.as_ref().map(Arc::downgrade);
        let interrupt_count = self.interrupt_count.clone();
        let interrupt_failures = self.interrupt_failures.clone();
        let interrupted = self.interrupted.clone();
        let sent = self.sent.clone();
        Some(crate::InterruptHandle::new(move || {
            let sender = sender.as_ref().and_then(|sender| sender.upgrade());
            let interrupt_count = interrupt_count.clone();
            let interrupt_failures = interrupt_failures.clone();
            let interrupted = interrupted.clone();
            let sent = sent.clone();
            async move {
                if let Some(count) = &interrupt_count {
                    count.0.fetch_add(1, Ordering::SeqCst);
                }
                if let Some(remaining) = &interrupt_failures {
                    // A `&mut self` session sends one cancel at a time, so the
                    // read-then-store cannot race another attempt.
                    let left = remaining.load(Ordering::SeqCst);
                    if left > 0 {
                        remaining.store(left - 1, Ordering::SeqCst);
                        // A transient cancel failure: the session (and with it the
                        // transport) stays open, so the caller may try the cancel
                        // again.
                        return Err(HarnessError::Transport {
                            harness: kind,
                            message: "the cancel request timed out".into(),
                        });
                    }
                }
                match interrupt_mode {
                    InterruptMode::Completes => {}
                    InterruptMode::Ignored => return Ok(()),
                    InterruptMode::Hangs => std::future::pending::<()>().await,
                }
                interrupted.store(sent.load(Ordering::SeqCst), Ordering::SeqCst);
                send_opt(
                    &sender,
                    HarnessEvent::TurnCompleted {
                        status: TurnStatus::Interrupted,
                        usage: Usage::default(),
                    },
                );
                Ok(())
            }
        }))
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        if let Some(error) = self
            .approval_failures
            .as_ref()
            .and_then(ApprovalFailures::take)
        {
            return Err(error);
        }
        if let Some(answers) = &self.approval_answers {
            answers
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((
                    approval_id.to_owned(),
                    decision,
                    option_id.map(str::to_owned),
                ));
        }
        self.emit(HarnessEvent::TextDelta {
            text: match option_id {
                Some(option) => {
                    format!("approval {approval_id}: {decision:?} ({option})")
                }
                None => format!("approval {approval_id}: {decision:?}"),
            },
        });
        Ok(())
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        let Some(receiver) = self.receiver.take() else {
            return futures::stream::empty().boxed();
        };
        // An agent that exits at startup delivers its handshake and nothing
        // else, so the daemon sees the stream close before it writes a prompt.
        let receiver: BoxStream<'static, HarnessEvent> = if self.immediate_stream_end {
            receiver.take(1).boxed()
        } else {
            receiver
        };
        // A test can hold the end of the stream open, so "the agent exited
        // after this turn" is ordered against everything else it does.
        match self.stream_end_gate.clone() {
            Some(gate) => receiver
                .take_until(async move { gate.wait().await })
                .boxed(),
            None => receiver,
        }
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn transport_health(&self) -> Option<TransportHealth> {
        Some(self.health.clone())
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        self.closed = true;
        self.health.close();
        if let Some(count) = &self.shutdown_count {
            count.note();
        }
        // Dropping the sender would end the stream; keep it alive until the
        // session is dropped so an in-flight event is not lost.
        Ok(())
    }

    async fn set_runtime_mode(
        &mut self,
        mode: rein_protocol::RuntimeMode,
    ) -> Result<(), HarnessError> {
        if !self.switchable {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "switching the permission mode on a live session".into(),
            });
        }
        if let Some(settings) = &self.settings {
            settings.note(SettingChange::Mode(mode));
        }
        if let Some(gate) = self.mode_reply_lost.take() {
            gate.wait().await;
            return Err(HarnessError::Transport {
                harness: self.kind,
                message: "permission reply was lost".into(),
            });
        }
        Ok(())
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        if let Some(values) = &self.echoed_env {
            // The shape an ACP adapter gives an agent's RPC error.
            return Err(HarnessError::Protocol {
                harness: self.kind,
                message: format!("agent error -32602: {model} refused for key {values}"),
            });
        }
        if !self.switchable {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "switching the model on a live session".into(),
            });
        }
        // An ACP agent cannot go back to its own default alias in place (there
        // is no "reset to default" method), but a fresh session starts on that
        // default. The fake answers the same way so a daemon test exercises the
        // deferral the real adapter produces.
        if matches!(self.kind, HarnessKind::Acp | HarnessKind::Antigravity)
            && self
                .default_models
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(model))
        {
            return Err(HarnessError::Deferred {
                harness: self.kind,
                feature: "the agent's default model".into(),
            });
        }
        self.current_model = model.to_string();
        if let Some(settings) = &self.settings {
            settings.note(SettingChange::Model(model.to_string()));
        }
        Ok(())
    }

    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        if !self.switchable {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "switching reasoning effort on a live session".into(),
            });
        }
        if let Some(settings) = &self.settings {
            settings.note(SettingChange::Effort(effort.map(str::to_string)));
        }
        Ok(())
    }

    async fn set_fast(&mut self, fast: bool) -> Result<(), HarnessError> {
        if !self.switchable {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "switching the fast tier on a live session".into(),
            });
        }
        if let Some(settings) = &self.settings {
            settings.note(SettingChange::Fast(fast));
        }
        Ok(())
    }

    fn stderr_tail(&self) -> String {
        self.stderr.clone()
    }
}

impl FakeSession {
    /// Queues one event on this session's stream.
    fn emit(&self, event: HarnessEvent) {
        send_opt(&self.sender, event);
    }

    /// Sends a turn's completion, optionally behind the completion gate.
    ///
    /// A gated completion waits until the test releases it, and is dropped when
    /// a Stop already ended the turn, so the fake never reports a second end.
    fn complete(&self, event: HarnessEvent, gated: bool) {
        match &self.completion_gate {
            Some(gate) if gated => {
                let gate = gate.clone();
                let sender = self.sender.clone();
                let interrupted = Arc::clone(&self.interrupted);
                let turn = self.sends;
                tokio::spawn(async move {
                    gate.wait().await;
                    if interrupted.load(Ordering::SeqCst) < turn {
                        send_opt(&sender, event);
                    }
                });
            }
            _ => self.emit(event),
        }
    }
}

fn send_opt(sender: &Option<Arc<EventSink>>, event: HarnessEvent) {
    // A closed receiver means the consumer went away; that is not an error for
    // the fake session, and the daemon handles the same case by shutting down.
    if let Some(sender) = sender {
        sender.try_send(event);
    }
}

fn uuid_like(path: &std::path::Path) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!(
        "{}-{nanos}",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

/// A minimal spec for tests.
pub fn test_spec() -> SessionSpec {
    SessionSpec {
        foreign: false,
        session_instructions: None,
        stable_instructions: None,
        prompt_suggestions: None,
        effort_named: false,
        workspace: PathBuf::from("/tmp/rein-workspace"),
        model: "test-model".into(),
        runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        resume_id: None,
        native_fork: false,
        native_fork_turn: None,
        mcp_endpoint: Some("http://127.0.0.1:9100/mcp".into()),
        env_overrides: BTreeMap::new(),
        attachments: Vec::new(),
        agent_id: None,
        rewind: None,
    }
}

/// Deterministic usage so the token, cost and throughput surfaces have
/// something real to render in e2e tests.
/// The context window the fake harness reports for every model.
pub const FAKE_CONTEXT_WINDOW: u64 = 200_000;

fn usage_for(text: &str) -> Usage {
    let output_tokens = (text.chars().count() as u64 / 4).max(8);
    Usage {
        input_tokens: 120 + text.chars().count() as u64 / 2,
        output_tokens,
        cached_input_tokens: 64,
        cost_micros: 0,
        duration_ms: 0,
        ..Usage::default()
    }
}

/// Applies the first `[[write:path]]content` directive in `text`.
///
/// Returns the relative path written. Traversal and absolute paths are
/// ignored: the fake harness must never write outside the session workspace.
fn parse_write_directive(text: &str) -> Option<(&str, &str)> {
    let start = text.find("[[write:")?;
    let rest = &text[start + "[[write:".len()..];
    let end = rest.find("]]")?;
    let relative = rest[..end].trim();
    if relative.is_empty()
        || relative.starts_with('/')
        || relative
            .split(['/', '\\'])
            .any(|component| component == ".." || component.is_empty())
    {
        return None;
    }
    let content = rest[end + 2..]
        .strip_prefix('\n')
        .unwrap_or(&rest[end + 2..]);
    Some((relative, content))
}

/// Writes the directive's file and returns its relative path with the real
/// diffstat against whatever was there before.
fn apply_write_directive(
    workspace: &Path,
    text: &str,
) -> Option<(String, rein_protocol::ToolStats)> {
    let (relative, content) = parse_write_directive(text)?;
    let path = workspace.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, content).ok()?;
    let (added, removed) = crate::stats::line_diff(&before, content);
    Some((
        relative.to_owned(),
        rein_protocol::ToolStats::Diff { added, removed },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Harness, HarnessSession, UserInput};

    async fn next(session: &mut dyn HarnessSession) -> HarnessEvent {
        session.events().next().await.expect("event")
    }

    #[tokio::test]
    async fn detects_and_starts_a_session() {
        let harness = FakeHarness::new();
        assert!(harness.detect().is_some());
        assert_eq!(harness.kind(), HarnessKind::ClaudeCode);

        let mut session = harness.start_session(test_spec()).await.unwrap();
        assert!(matches!(
            next(session.as_mut()).await,
            HarnessEvent::SessionStarted { .. }
        ));
    }

    #[tokio::test]
    async fn write_directive_edits_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = test_spec();
        spec.workspace = dir.path().to_path_buf();
        let mut session = FakeHarness::new().start_session(spec).await.unwrap();
        let mut events = session.events();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::SessionStarted { .. })
        ));
        session
            .send(UserInput {
                text: "edit it [[write:src/lib.rs]]fn main() {}\n".into(),
                attachments: Vec::new(),
            })
            .await
            .unwrap();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::ToolCall { .. })
        ));
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::ToolCall { .. })
        ));
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::TextDelta { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap(),
            "fn main() {}\n"
        );
        assert!(
            parse_write_directive("[[write:../escape]]x").is_none(),
            "traversal is refused"
        );
    }

    #[tokio::test]
    async fn undetected_harness_refuses_to_start() {
        let result = FakeHarness::undetected().start_session(test_spec()).await;
        assert!(matches!(result, Err(HarnessError::NotDetected { .. })));
    }

    #[tokio::test]
    async fn send_echoes_and_completes_the_turn() {
        let mut session = FakeHarness::new().start_session(test_spec()).await.unwrap();
        let mut events = session.events();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::SessionStarted { .. })
        ));

        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .unwrap();

        assert_eq!(
            events.next().await,
            Some(HarnessEvent::TextDelta {
                text: "echo: hello".into()
            })
        );
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::Usage { .. })
        ));
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::ContextUsage {
                window: Some(FAKE_CONTEXT_WINDOW),
                ..
            })
        ));
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn interrupt_reports_an_interrupted_turn() {
        let mut session = FakeHarness::new().start_session(test_spec()).await.unwrap();
        let mut events = session.events();
        let _ = events.next().await;

        session.interrupt().await.unwrap();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::TurnCompleted {
                status: TurnStatus::Interrupted,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn approvals_are_answered_through_the_event_stream() {
        let mut session = FakeHarness::new().start_session(test_spec()).await.unwrap();
        let mut events = session.events();
        let _ = events.next().await;

        session
            .respond_approval("approval-1", ApprovalDecision::Approve, Some("opt_allow"))
            .await
            .unwrap();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::TextDelta { text }) if text.contains("approval-1")
        ));
    }

    #[tokio::test]
    async fn scripted_events_are_replayed_in_order() {
        let script = vec![
            HarnessEvent::TextDelta { text: "one".into() },
            HarnessEvent::TextDelta { text: "two".into() },
        ];
        let mut session = FakeHarness::with_events(script)
            .start_session(test_spec())
            .await
            .unwrap();
        let mut events = session.events();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::SessionStarted { .. })
        ));
        assert_eq!(
            events.next().await,
            Some(HarnessEvent::TextDelta { text: "one".into() })
        );
        assert_eq!(
            events.next().await,
            Some(HarnessEvent::TextDelta { text: "two".into() })
        );
    }

    #[tokio::test]
    async fn limit_marker_emits_a_limit_before_completion() {
        let mut session = FakeHarness::new().start_session(test_spec()).await.unwrap();
        let mut events = session.events();
        assert!(matches!(
            events.next().await,
            Some(HarnessEvent::SessionStarted { .. })
        ));

        session
            .send(UserInput {
                text: "[rein-limit]".into(),
                attachments: Vec::new(),
            })
            .await
            .unwrap();

        let mut saw_usage = false;
        let mut reset_at = None;
        loop {
            match events.next().await.expect("event") {
                HarnessEvent::Usage { .. } => saw_usage = true,
                HarnessEvent::LimitHit {
                    reset_at: at,
                    auto_resume,
                } => {
                    assert!(auto_resume);
                    reset_at = at;
                }
                HarnessEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_usage, "limit marker still reports usage");
        assert!(reset_at.is_some(), "limit carries a reset time");
    }

    #[tokio::test]
    async fn shutdown_rejects_further_sends() {
        let mut session = FakeHarness::new().start_session(test_spec()).await.unwrap();
        session.shutdown().await.unwrap();
        assert!(
            session
                .send(UserInput {
                    text: "late".into(),
                    attachments: Vec::new(),
                })
                .await
                .is_err()
        );
    }
}
