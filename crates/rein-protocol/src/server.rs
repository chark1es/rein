//! Daemon-to-client frames, responses and events.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::blob::{BlobDownload, BlobInfo, MessageImage, UploadState, UploadTicket};
use crate::common::{
    AgentState, ApprovalKind, ApprovalOption, HostSummary, Item, ThreadSummary, ToolCall,
    TurnStatus, Usage,
};
use crate::ids::{DeviceId, HostId, SubagentId, ThreadId, TurnId};
use crate::subagents::SubagentView;
use crate::terminal::{TerminalExitNotice, TerminalInfo, TerminalShell};

/// The thread-lifecycle model this protocol speaks (ADR-056).
pub const THREAD_LIFECYCLE: u32 = 6;

fn legacy_thread_lifecycle() -> u32 {
    1
}

/// An older daemon does not say whether the connection may edit a setting;
/// the client offers it and goes back if the daemon refuses.
fn editable_by_default() -> bool {
    true
}

/// One frame sent by the daemon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerFrame {
    /// The number of saved threads still awaiting recovery on this computer.
    DamagedThreadCountChanged {
        /// Includes only threads still held for repair.
        count: u32,
    },
    /// This computer's Labs switch changed (ADR-176).
    ThreadMovesChanged {
        /// Whether new moves are allowed.
        enabled: bool,
    },
    /// Badges for one opted-in folder listing.
    FolderBadges {
        /// Requested workspace.
        workspace: String,
        /// Requested directory.
        path: String,
        /// Opaque id from the request.
        listing_id: String,
        /// Dirty entries only.
        badges: Vec<(String, crate::GitFileStatus)>,
    },
    /// A Git action changed a workspace this client read.
    GitStatusChanged {
        /// Workspace to refresh.
        workspace: String,
    },
    /// Reply to one [`crate::ClientFrame`].
    Response {
        /// The `id` from the request being answered.
        #[ts(type = "number")]
        id: u64,
        /// Success payload or a typed protocol error.
        result: Result<ResponseBody, ProtoError>,
    },
    /// An event on the daemon-global ordered stream.
    Event {
        /// Durable, daemon-global monotonically increasing sequence number.
        ///
        /// The value survives daemon restarts and is shared by every thread, so
        /// a client resumes by passing the last value it applied (ADR-003).
        #[ts(type = "number")]
        seq: u64,
        /// The event itself.
        event: Event,
    },
    /// The connection's cursor moved past journal events it left out
    /// (ADR-114).
    ///
    /// Sent only to a connection that named the threads it follows
    /// ([`crate::ClientRequest::WatchThreads`]), and at most a few times a
    /// second: a client resumes from it as from an event's `seq`, so a
    /// reconnect does not replay detail it chose not to receive.
    Watermark {
        /// Highest daemon-global sequence the connection has passed.
        #[ts(type = "number")]
        seq: u64,
    },
    /// An ephemeral terminal notice, outside the durable thread event log.
    ///
    /// Terminal exit carries no durable sequence: the terminal id is scoped to
    /// one daemon run and a reconnecting client learns the status from
    /// [`ResponseBody::Terminals`] or [`ResponseBody::TerminalAttached`].
    TerminalEvent {
        /// The terminal that changed.
        event: TerminalExitNotice,
    },
    /// An ephemeral CLIProxyAPI change, outside the durable thread log.
    ///
    /// Proxy profiles are daemon-global rather than thread-scoped, so they do
    /// not carry a sequence number. A client re-reads the list with
    /// [`crate::ClientRequest::ListProxyProfiles`] after a reconnect.
    ProxyEvent {
        /// The change.
        event: crate::proxy::ProxyEvent,
    },
    /// A live metering frame, outside the durable thread log.
    ///
    /// Counters are throttled to about one per second and a reconnecting client
    /// learns the authoritative totals from the ledger (`GetUsage`) or from
    /// the thread summary instead.
    UsageEvent {
        /// The tick, limit status or schedule change.
        event: crate::usage::UsageStreamEvent,
    },
    /// A fresh account-limits report, outside the durable log (ADR-065).
    ///
    /// Sent on the `usage` topic after each background read and each
    /// refresh, already merged across machines like
    /// [`ResponseBody::AccountLimits`]. A reconnecting client asks again
    /// with [`crate::ClientRequest::GetAccountLimits`]; frames are not
    /// replayed.
    AccountLimitsChanged {
        /// The whole report.
        report: crate::usage::AccountLimitsReport,
    },
    /// Stepped output of a running harness update, outside the durable log.
    ///
    /// A reconnecting client re-reads the versions with
    /// [`crate::ClientRequest::ListHarnessVersions`]; the stream is not replayed.
    HarnessEvent {
        /// One output line or the final result.
        event: crate::HarnessUpdateEvent,
    },
    /// Progress of a harness install or sign-in (ADR-116), outside the
    /// durable log. A reconnecting client re-reads the state with
    /// [`crate::ClientRequest::GetHarnessSetup`]; frames are not replayed.
    HarnessSetupEvent {
        /// One step's start, output, prompt or result.
        event: crate::HarnessSetupEvent,
    },
    /// Progress of an update of this machine, outside the durable log
    /// (ADR-095). Not replayed; the client that asked follows it live and
    /// proves the install by reconnecting.
    HostUpdateEvent {
        /// The request and its new stage.
        event: crate::HostUpdateEvent,
    },
    /// The newest release this machine would install changed after the
    /// client's `Hello` (ADR-138), on the `hosts` topic: what
    /// [`crate::SelfUpdate::available_version`] would say now. Not replayed;
    /// a reconnecting client reads it from its new `Hello`. A client that
    /// does not know this frame ignores it.
    HostUpdateAvailable {
        /// The version, or `None` when there is none any more.
        available_version: Option<String>,
    },
    /// This machine's load warnings changed after the client's `Hello`
    /// (ADR-140), on the `hosts` topic: a level moved, or which agents are
    /// the heaviest. Not replayed; a reconnecting client reads the state from
    /// its new `Hello`. A client that does not know this frame ignores it.
    HostLoadChanged {
        /// The whole state, as `Hello` would say it now.
        load: crate::HostLoad,
    },
    /// This computer's colour changed after the client's `Hello` (ADR-150),
    /// on the `hosts` topic. Not replayed; a reconnecting client reads it
    /// from its new `Hello`. A client that does not know this frame ignores
    /// it.
    MachineAppearance {
        /// What is saved now.
        appearance: crate::MachineAppearance,
    },
    /// The computer's home-screen widgets changed (ADR-276), on the `hosts`
    /// topic. Not replayed; a reconnecting client reads the list with
    /// [`crate::ClientRequest::HomeWidgets`].
    HomeWidgetsChanged {
        /// The whole list.
        view: crate::home_widgets::HomeWidgetsView,
    },
    /// One harness's model list changed, outside the durable log.
    ///
    /// A reconnecting client re-reads every list with
    /// [`crate::ClientRequest::ListHarnessModels`].
    HarnessModelsEvent {
        /// The harness's new catalogue.
        catalog: crate::HarnessModelCatalog,
    },
    /// An ephemeral scheduled-task change, outside the durable thread log.
    ///
    /// A reconnecting client re-reads the list with
    /// [`crate::ClientRequest::ListSchedules`].
    ScheduleEvent {
        /// The task that was created, changed or deleted.
        event: crate::ScheduleEvent,
    },
    /// An ephemeral conversation-import progress frame, outside the durable log.
    ///
    /// A reconnecting client asks again with
    /// [`crate::ClientRequest::SessionImportStatus`]; progress is not replayed.
    ImportEvent {
        /// The latest state of the run.
        event: crate::import::ImportEvent,
    },
    /// This machine's Thread groups switch changed (ADR-145), on the
    /// `threads` topic, so every device lists its threads in or out of their
    /// groups at once. Not replayed; a reconnecting client reads it from its
    /// new `Hello`. A client that does not know this frame ignores it.
    ThreadGroupsChanged {
        /// Whether Thread groups is on now.
        enabled: bool,
    },
    /// An ephemeral clone progress frame, outside the durable log.
    ///
    /// A reconnecting client asks again with
    /// [`crate::ClientRequest::ListProjectClones`]; progress is not replayed.
    ProjectCloneEvent {
        /// The clone's latest state.
        event: crate::projects::ProjectCloneEvent,
    },
    /// An ephemeral project-action frame (ADR-147): a `rein.json` action
    /// started, ended or was skipped.
    ///
    /// A reconnecting client asks again with
    /// [`crate::ClientRequest::ListProjectActionRuns`].
    ProjectActionEvent {
        /// The run's latest state.
        event: crate::ProjectActionEvent,
    },
    /// The dev servers of the thread this connection watches changed
    /// (ADR-158). Not replayed: a reconnecting client watches again.
    LocalServersChanged {
        /// The new list.
        view: crate::local_servers::LocalServersView,
    },
    /// An agent's browser call for the desktop app hosting agents' tabs on
    /// this connection (ADR-148). Answer it with `browser` `reply` and the
    /// same `call_id`. Not replayed: a call waits only for the connection it
    /// was sent to.
    BrowserCall {
        /// The call's id, unique on the daemon.
        #[ts(type = "number")]
        call_id: u64,
        /// The thread whose agent called.
        thread_id: crate::ids::ThreadId,
        /// What to do.
        op: crate::browser::BrowserOp,
    },
    /// The computer's agent browser setting changed (ADR-148), sent to every
    /// connection that read it or hosts tabs, so a desktop app offers or
    /// stops hosting when another device turns it on or off.
    BrowserAgentChanged {
        /// The new setting.
        settings: crate::browser::BrowserAgentSettings,
    },
    /// The computer's own browser changed: its switch, a profile or a tab
    /// (ADR-283), on the `hosts` topic. It carries no address or title; a
    /// client that shows the browser reads it again.
    ServerBrowserChanged {
        /// The change's number, as in
        /// [`crate::server_browser::ServerBrowserView::revision`].
        #[ts(type = "number")]
        revision: u64,
    },
    /// A tab of the computer's own browser this connection watched stopped
    /// coming (ADR-283). Its stream id is not reused.
    ServerBrowserStreamEnded {
        /// The watch's stream id.
        stream_id: u32,
        /// Why.
        reason: crate::server_browser::ServerBrowserStreamEnd,
    },
    /// An agent reads or changes this app's theme and sidebar. Answer it with
    /// `app_appearance` `reply` and the same `call_id`. Not replayed: a call
    /// waits only for the connection it was sent to.
    AppAppearanceCall {
        /// The call's id, unique on the daemon.
        #[ts(type = "number")]
        call_id: u64,
        /// What to do.
        op: crate::app_appearance::AppAppearanceOp,
    },
    /// A tunnel this connection opened closed (ADR-158). Its stream id is
    /// not reused on the connection.
    TunnelClosed {
        /// The tunnel's stream id.
        stream_id: u32,
        /// Why.
        reason: crate::local_servers::TunnelCloseReason,
    },
    /// This machine's Labs → **Devices** switch changed (ADR-153), on the
    /// `hosts` topic.
    DevicesEnabled {
        /// Whether it is on.
        enabled: bool,
        /// Settings → Labs → **Agents can use devices**.
        agent_tools: bool,
        /// The change's number, as in
        /// [`crate::devices::DevicesSettingsView::revision`].
        #[ts(type = "number")]
        revision: u64,
    },
    /// An agent opened a device in its thread's Device tab, or closed it
    /// (ADR-153), on the `hosts` topic. Not replayed: a listing's
    /// [`crate::devices::DevicesView::open`] says what is open.
    DevicePanel {
        /// The agent's thread.
        thread_id: ThreadId,
        /// The device.
        device_id: String,
        /// `true` to show it, `false` to take it off the tab.
        open: bool,
    },
    /// A device screen this connection watched stopped coming (ADR-153). Its
    /// stream id is not reused on the connection.
    DeviceStreamEnded {
        /// The watch's stream id.
        stream_id: u32,
        /// Why.
        reason: crate::devices::DeviceStreamEnd,
    },
}

/// A device paired directly (LAN/tailnet) with this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DirectDevice {
    /// Noise static key, hex. Identifies the device for a revoke.
    pub key: String,
    /// Scopes the device holds.
    pub scopes: Vec<crate::connect::PairScope>,
    /// When it paired; absent for devices paired before this was recorded.
    pub paired_at: Option<DateTime<Utc>>,
    /// Whether it has a live secure session right now.
    pub connected: bool,
}

/// A thread that could not be restored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct DamagedThread {
    /// Reserved thread id.
    pub thread_id: ThreadId,
    /// Saved conversation title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    /// Project folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_path: Option<String>,
    /// Working folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workspace_path: Option<String>,
    /// Last recorded activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_activity: Option<DateTime<Utc>>,
    /// Stable reason code.
    pub reason: String,
    /// What could not be read.
    pub message: String,
    /// Held queued and claimed messages, when readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub queued: Option<u32>,
    /// Held wake-ups and schedules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub schedules: Option<u32>,
    /// Held pull request watches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub watches: Option<u32>,
    /// Child threads still attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub children: Option<u32>,
}

/// One durable event with its daemon-global sequence number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct SeqEvent {
    /// Durable daemon-global sequence.
    #[ts(type = "number")]
    pub seq: u64,
    /// The projected event.
    pub event: Event,
}

/// Successful response payloads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseBody {
    /// Completed the connection handshake.
    Hello {
        /// Protocol version the daemon speaks.
        protocol_version: u32,
        /// Daemon build version.
        server_version: String,
        /// Device id the daemon resolved for this connection.
        device_id: DeviceId,
        /// Connect machine id this daemon owns, when it is signed in.
        ///
        /// It comes from the daemon's own stored connect session, never from
        /// the connecting device's claim, so a client can treat it as the
        /// machine a direct socket actually reached. Absent for a signed-out
        /// daemon and for an older daemon that does not report it.
        #[serde(default)]
        daemon_machine_id: Option<String>,
        /// Host id of the machine this daemon runs on.
        ///
        /// Every daemon-scoped request that names a host (skills, the
        /// filesystem, terminals) uses this id for "this machine". Hosts in
        /// `hosts` that are not this one are entries the daemon can see but
        /// does not execute on.
        local_host: HostId,
        /// Hosts this daemon can route to.
        hosts: Vec<HostSummary>,
        /// The daemon machine's IANA time zone, such as `Europe/Berlin`.
        ///
        /// An editor that creates a schedule uses this as the default, so a
        /// floating date and time mean the daemon's wall clock rather than a
        /// phone in another zone. An older daemon omits it; the client falls
        /// back to its own zone.
        #[serde(default)]
        daemon_timezone: String,
        /// The thread-lifecycle model the daemon speaks.
        ///
        /// `1` (and an older daemon, which omits it) is ADR-004's three
        /// tabs: only `SetThreadTab` and `Snooze` place a thread. `2` is
        /// ADR-056's stored settlement, pins and order keys, with the
        /// `SettleThread`, `PinThread`, `VisitThread` and related requests.
        /// `3` adds a drag's whole move in one request (`placement` and
        /// `section_keys`) and the shared snooze options in
        /// `ThreadLifecycleSettings`. `4` settles threads from their linked
        /// pull requests' merges and closes, honouring `settle_on_merge`.
        /// `5` makes `CreateThread` idempotent by its `start_id` and echoes
        /// the id on the new thread's summary (ADR-062). `6` adds
        /// `ArchiveThread`, `UnarchiveThread` and `MarkThreadUnread`, and
        /// `archived_at` on the summary (ADR-274).
        #[serde(default = "legacy_thread_lifecycle")]
        #[ts(as = "Option<u32>", optional)]
        thread_lifecycle: u32,
        /// Whether the daemon answers `GetAccountLimits` and its settings
        /// requests (ADR-064/064).
        ///
        /// A daemon that predates them omits it (`false`): it cannot parse
        /// those requests and answers them with an error the client cannot
        /// match to the request, so a client checks this before asking.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        account_limits: bool,
        /// Whether the daemon answers `GetUsagePrices` and `SetUsagePrices`.
        ///
        /// Omitted (`false`) by a daemon that predates custom prices, for the
        /// same reason as `account_limits`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        usage_prices: bool,
        /// Whether the daemon answers `SetHiddenUsageModels` and reports
        /// `UsagePrices::hidden`.
        ///
        /// Omitted (`false`) by a daemon that predates hidden models, for the
        /// same reason as `account_limits`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        usage_hidden_models: bool,
        /// Whether the daemon answers `Memory` requests (ADR-085).
        ///
        /// This says the daemon speaks the memory protocol, not that memory is
        /// on: `MemoryRequest::GetSettings` reports the Labs switch. Omitted
        /// (`false`) by a daemon that predates memory, for the same reason as
        /// `account_limits`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        memory: bool,
        /// Whether the daemon answers `Instructions` requests (ADR-242),
        /// whether or not memory is on. Omitted (`false`) by an older daemon.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        instructions: bool,
        /// Whether the daemon answers `Workflow` requests (ADR-152).
        ///
        /// This says the daemon speaks the workflow protocol, not that
        /// workflows are on: `WorkflowRequest::GetSettings` reports the Labs
        /// switch. Omitted (`false`) by a daemon that predates workflows, for
        /// the same reason as `account_limits`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        workflows: bool,
        /// Whether the daemon answers `SetUsageModelMerges`, reports
        /// `UsagePrices::merged` and merges a report that asks for
        /// `merge_models`.
        ///
        /// Omitted (`false`) by a daemon that predates merging, for the same
        /// reason as `account_limits`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        usage_model_merges: bool,
        /// A random id this daemon's journal was created with (ADR-094).
        ///
        /// It changes only when the journal does (a new data directory, a
        /// wiped database), which is exactly when sequence numbers start over.
        /// A client keys its saved threads by it, so a cache is never applied
        /// to a different daemon or to a journal whose sequences restarted,
        /// whatever address reached it. Omitted by an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<String>", optional)]
        journal_id: Option<String>,
        /// Whether the daemon makes `SendMessage` idempotent by its
        /// `client_message_id` (ADR-093).
        ///
        /// A client resends a message whose answer it lost only when this is
        /// set: an older daemon omits it (`false`), ignores the id, and would
        /// append the message a second time.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        client_message_ids: bool,
        /// Whether damaged thread exports count omitted events and Subscribe can watch the damaged thread count.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        thread_recovery_counts: bool,
        /// Whether Subscribe checks since_boot_id against the journal at each restart.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        resume_boot_ids: bool,
        /// Whether StartSideChat joins retries by start_id.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        side_chat_start_ids: bool,
        /// Whether Linear and Jira can check the destination of a new issue.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        issue_create_expectations: bool,
        /// Whether queue actions check the revision of a message and rows carry client ids.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        queue_message_revisions: bool,
        /// Whether summaries report the permission mode of the running turn.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        turn_runtime_modes: bool,
        /// How another rein can update this machine, and whether this
        /// connection may ask (ADR-095). An older daemon omits it: it cannot
        /// be updated from elsewhere.
        #[serde(default)]
        #[ts(optional)]
        self_update: Option<crate::SelfUpdate>,
        /// Whether this connection may ask the daemon to sign this computer
        /// in to rein-connect (`StartConnectSignIn`, ADR-096): set on the
        /// local socket of a daemon that answers it, never on a session from
        /// another device. An older daemon omits it (`false`): it cannot parse
        /// the request and answers with an error the client cannot match to
        /// it, so a client checks this before asking.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        connect_sign_in: bool,
        /// Whether the daemon answers `RegenerateThreadTitle`,
        /// `MoveThreadToProject`, `TurnChatIntoProject` and `StartSideChat`
        /// (ADR-112). An older daemon omits it (`false`), so a client hides
        /// those actions instead of sending a request it cannot parse.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        thread_extras: bool,
        /// Whether the daemon reads `rein.json` and answers the project
        /// config requests (ADR-147). An older daemon omits it (`false`), so
        /// a client says to update that computer instead of asking.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        project_config: bool,
        /// Whether the daemon can rewrite unsent drafts with `EnhancePrompt`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        prompt_enhancement: bool,
        /// Whether turns running when this daemon restarts continue
        /// afterwards (ADR-117): the machine's **Continue threads after
        /// restarts** setting. Present only from a daemon that keeps such
        /// turns and answers `ContinueThread` and
        /// `SetThreadContinueAfterRestart`; an older daemon omits it, and its
        /// turns stop with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        continue_after_restart: Option<bool>,
        /// Whether the daemon answers `SearchThreads` (ADR-110).
        ///
        /// Omitted (`false`) by a daemon that predates it; a client then
        /// searches only the thread fields it already holds.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        thread_search: bool,
        /// This client may inspect and retry damaged threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        thread_recovery: Option<bool>,
        /// Threads awaiting recovery on this computer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        damaged_thread_count: Option<u32>,

        /// Whether this machine is usually on (ADR-115): `true` when the
        /// daemon ran 22 hours a day on two of the last three days, `false`
        /// when it missed that on two of them (a laptop that sleeps), and
        /// omitted until two whole days are measured or by an older daemon.
        ///
        /// A client connected to several computers does not wait on, or warn
        /// about, one that is often offline while another is up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        always_on: Option<bool>,
        /// Whether the daemon understands `WatchThreads` and sends
        /// `watermark` frames (ADR-114). An older daemon omits it (`false`)
        /// and sends every thread's events, as a client that never asks gets.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        thread_watch: bool,
        /// A random id this daemon process chose when it started (ADR-114).
        ///
        /// A restart re-reads some thread fields from disk (a branch, a linked
        /// worktree) without journaling a summary, so a client keeps the
        /// thread list it holds across a reconnect only when this is the id
        /// it read that list from. An older daemon omits it, and the client
        /// reads the list again, as it always did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<String>", optional)]
        daemon_boot_id: Option<String>,
        /// Whether the daemon answers `LocalServers` requests and accepts
        /// `tunnel_data` and `tunnel_ack` binary frames (ADR-158). An older
        /// daemon omits it (`false`); a client then says the computer needs an
        /// update instead of sending a request it cannot parse.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        local_servers: bool,
        /// Whether the daemon answers `HomeWidgets` requests (ADR-276). An
        /// older daemon omits it (`false`) and has no widgets to show.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        home_widgets: bool,
        /// Whether the daemon answers `LocalSpeech` requests: speech models
        /// it downloads and runs itself. An older daemon omits it (`false`).
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        local_speech: bool,
        /// Whether local speech reports saved downloads and supports removing them.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        local_speech_partials: bool,
        /// Whether removal preserves local dictation and TranscribeAudio honors local_only.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        local_speech_guard: bool,
        /// Whether the daemon checks the speech epoch at audio upload.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        speech_epochs: bool,
        /// Whether recording epochs also bind the chosen generator and endpoint.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        speech_destinations: bool,
        /// Whether the daemon answers `ProjectFolders` and reads the object
        /// form of `CreateThread.worktree` (ADR-278). An older daemon omits
        /// it (`false`); a client then offers the project's own folder only.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        project_folders: bool,
        /// Whether the daemon answers `VoiceWords` (ADR-282). An older daemon
        /// omits it (`false`); a client then dictates without a project's
        /// spellings and offers no transcript cleanup.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        voice_words: bool,
        /// Whether the daemon answers `Browser` requests: the agent browser
        /// setting and hosting agents' tabs (ADR-148). An older daemon omits
        /// it (`false`); a client then says the computer needs an update.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        browser_agent: bool,
        /// Whether the daemon answers `ServerBrowser` requests: a browser on
        /// the computer itself (ADR-283). An older daemon omits it (`false`).
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        server_browser: bool,
        /// Whether the daemon takes `AppAppearance` requests, so its agents
        /// can read and change this app's theme and sidebar. An older daemon
        /// omits it (`false`), and an app offers it nothing.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        app_appearance: bool,
        /// The administrator's policy this computer runs under. Absent on an
        /// unmanaged computer and from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        managed_policy: Option<crate::ManagedPolicySummary>,
        /// This machine's Labs → **Devices** switch, from a daemon that
        /// answers `Devices` requests and sends `device_frame` binary frames
        /// (ADR-153). Later changes come as [`ServerFrame::DevicesEnabled`] on
        /// the `hosts` topic. An older daemon omits it, and clients show no
        /// Device tab for it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        devices: Option<bool>,
        /// This machine's load warnings (ADR-140); later changes come as
        /// [`ServerFrame::HostLoadChanged`] on the `hosts` topic. A daemon
        /// that predates them omits it, and answers no `ForceStopAgent`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        host_load: Option<crate::HostLoad>,
        /// This machine's Thread groups switch (ADR-145), from a daemon that
        /// answers `SetThreadGroup`, `RenameThreadGroup` and
        /// `UngroupThreads`. An older daemon omits it: its threads have no
        /// groups and cannot join one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        thread_groups: Option<bool>,
        /// Whether `UngroupThreads` reads `thread_ids`. An older daemon omits it
        /// and would take out the whole group up to the cutoff.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        ungroup_members: Option<bool>,
        /// This computer's Labs switch. Absent on older daemons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        thread_moves: Option<bool>,
        /// The name this computer goes by on every device (ADR-141): the one a
        /// person gave it, or else its host name. Present from a daemon that
        /// answers `SetComputerName`; an older daemon omits it, and a client
        /// then names the computer after its own host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<String>", optional)]
        computer_name: Option<String>,
        /// Whether this daemon stores a computer colour and answers
        /// [`crate::ClientRequest::SetMachineAppearance`] (ADR-150). An older
        /// daemon omits it, and clients say to update it to pick a colour.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        machine_appearance: bool,
        /// This computer's look (ADR-150); default from an older daemon.
        #[serde(default)]
        #[ts(as = "Option<crate::MachineAppearance>", optional)]
        appearance: crate::MachineAppearance,
        /// Whether this daemon reads `op://` references and opens secret
        /// cards (ADR-151). An older daemon omits it, and Settings → Secrets
        /// says to update it.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        secrets: bool,
        /// Whether `fs_delete` honours `base_etag` and refuses symlinked
        /// paths (ADR-222). An older daemon omits it and deletes whatever
        /// the path holds, so a client never sends a revert's delete to it.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        guarded_delete: bool,
        /// Revert verifies a checkpoint and refuses linked writes and deletes.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        guarded_revert: bool,
        /// Whether the daemon answers `FsSearchCancel` (ADR-209). An older
        /// daemon omits it: it cannot parse the request, so a client does not
        /// send it there.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        fs_search_cancel: bool,
        /// Whether the daemon answers `FsFindFiles` (ADR-256). An older
        /// daemon omits it, and a client lists folders one by one instead.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        fs_find_files: bool,
        /// Whether the daemon answers `FsDownload` (ADR-256). An older daemon
        /// omits it, and a client reads a file with `fs_read`, up to one frame.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        fs_download: bool,
        /// Whether the daemon answers `GetJournalSpace` and
        /// `ReclaimJournalSpace` (ADR-263). An older daemon omits it and
        /// cannot parse them, and a client shows nothing for it.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        journal_space: bool,
        /// Whether a webhook task keeps `webhook_filters` (ADR-268). An older
        /// daemon omits it and would run the task for every delivery, so a
        /// client offers no filters there.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        schedule_filters: bool,
        /// Schedule edits can require the last observed updated_at.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        schedule_revision: bool,
        /// A question interrupted by a restart can be answered by message.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        restart_questions: bool,
        /// Project override writes can name and compare individual fields.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        project_override_fields: bool,
        /// The daemon answers [`crate::ClientRequest::Ping`] ahead of
        /// running requests (ADR-204). An older daemon omits it, and a
        /// client keeps probing with `list_hosts`.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        ping: bool,
        /// The daemon's clock when it answered. A client keeps how far it
        /// runs from its own clock and compares the daemon's timestamps (a
        /// message's age, the queued-turn window) on the daemon's clock, so
        /// a computer whose clock is off (a WSL or VM clock after the host
        /// slept) is not misread. An older daemon omits it; the client then
        /// compares on its own clock, as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        daemon_now: Option<DateTime<Utc>>,
        /// The daemon answers the MCP `create` and `update` requests. An
        /// older daemon omits it and cannot parse them, so a client's editor
        /// falls back to `upsert` there.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        mcp_edits: bool,
        /// The daemon reads `GetThread`'s `tail_turns` and `before_seq` and
        /// answers with `earlier` (ADR-229). An older daemon omits it, and a
        /// client reads a thread from its start.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        thread_tail: bool,
        /// The daemon keeps multi-frame PTY input together (ADR-307).
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        terminal_paste: bool,
        /// The daemon confirms complete PTY pastes on request (ADR-307).
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        terminal_paste_ack: bool,
        /// The client can request folder badges and Git invalidations separately.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        workspace_updates: bool,
        /// Working file diffs include the etag of the bytes read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        diff_etags: Option<bool>,
        /// Message identities, progressive file lists and branch pages (ADR-314).
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        search_details: bool,
        /// Push and PR requests can opt into long pre-push hooks.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        long_push: bool,
        /// Checks git `expect`, `clear_worktrees.seen` and `forge_rerun_checks.expected_head` before it writes. Absent
        /// from an older daemon, which ignores them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        pinned_writes: Option<bool>,
        /// Checks for new unstaged edits before describing or committing selected staged files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        staged_selections: Option<bool>,
        /// A thread action, a Stop or an approval answer may be sent again
        /// after a dropped connection (ADR-210): the daemon runs a request
        /// wrapped in `once` at most once per action id and answers later
        /// copies with the first one's answer, ignores a Stop whose
        /// `turn_id` is no longer the running turn, and answers a repeat of
        /// an approval answer it already took with `Ack`. An older daemon
        /// omits it, and a client then never sends `once` or resends any of
        /// them.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        idempotent_actions: bool,
        /// Whether the daemon reads `SpawnSubagentRequest::launch`: a child's
        /// title, role, stricter mode, plan mode, configured agent and
        /// request id. An older daemon omits it (`false`) and would ignore
        /// the field, so the child would run with more than was asked for; a
        /// client never sends those choices there.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        subagent_launch: bool,
        /// Whether the daemon answers `ForgePrActions`, `ForgeActOnPr` and
        /// `StartOnPullRequest` (ADR-266). An older daemon omits it, and a
        /// client offers none of them.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        pr_actions: bool,
    },
    /// Answer to `PrepareHostUpdate`, `CommitHostUpdate` and
    /// `CancelHostUpdate`: accepted, or why not.
    HostUpdate {
        /// Why the request was refused; absent when it was accepted.
        refused: Option<crate::HostUpdateFailure>,
    },
    /// Host list.
    Hosts {
        /// Reachable hosts.
        hosts: Vec<HostSummary>,
    },
    /// Thread list.
    Threads {
        /// Matching threads.
        threads: Vec<ThreadSummary>,
        /// The journal head, read before the summaries (ADR-204).
        ///
        /// Every event at or below it is in the list; a client keeps any row
        /// it holds from a later event instead of the list's copy. An older
        /// daemon omits it, and a client then takes the list as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number", optional)]
        head_seq: Option<u64>,
        /// Threads awaiting recovery on this computer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        damaged_thread_count: Option<u32>,
    },
    /// Saved threads that could not be opened.
    DamagedThreads {
        /// Threads awaiting recovery.
        threads: Vec<DamagedThread>,
    },
    /// One page of readable events.
    DamagedThreadExport {
        /// Unreadable events omitted from this page, excluding any deferred to the next page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        omitted_count: Option<u32>,
        /// Readable events in transcript order.
        events: Vec<SeqEvent>,
        /// Resume after this sequence.
        #[ts(type = "number")]
        next_seq: u64,
        /// Another page follows.
        more: bool,
        /// What could not be included.
        note: String,
    },
    /// Answer to `SearchThreads`: matching threads, pull requests first, then
    /// newest messages first.
    ThreadSearch {
        /// One entry per thread: its pull request, or else its newest matching
        /// message.
        hits: Vec<crate::ThreadSearchHit>,
        /// Older messages remain unsearched: ask again with this as
        /// `before_seq`. Absent when the whole journal was searched.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        next_before_seq: Option<u64>,
    },
    /// One thread, its summary, and any events after the requested sequence.
    Thread {
        /// Current projection.
        summary: ThreadSummary,
        /// Events the client has not seen, each with its durable sequence.
        events: Vec<SeqEvent>,
        /// Next sequence the client should ask for.
        #[ts(type = "number")]
        next_seq: u64,
        /// Whether more events follow this page.
        ///
        /// A paired client's answer must fit one transport frame, so a long
        /// replay arrives in pages; ask again from `next_seq` while this is
        /// true. Older daemons never set it, and an unset value means no more.
        #[serde(default)]
        more: bool,
        /// Older events exist below this sequence (ADR-229): the answer to a
        /// `tail_turns` ask left them out. Ask with it as `before_seq` to
        /// read the turns before. Absent when nothing older is left out, and
        /// from a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        earlier: Option<u64>,
    },
    /// A thread was created and its first turn is durable.
    ///
    /// The client uses these ids to reconcile the optimistic row it rendered
    /// before the round trip, without waiting for `thread_upserted`.
    ThreadCreated {
        /// New thread id.
        thread_id: ThreadId,
        /// Turn enqueued for the first prompt.
        turn_id: TurnId,
        /// Current projection of the new thread.
        summary: ThreadSummary,
    },
    /// A thread was forked at a settled turn.
    ///
    /// The new thread starts with the copied transcript and no live session;
    /// its first message starts one. The source thread is unchanged.
    ThreadForked {
        /// New thread id.
        thread_id: ThreadId,
        /// Current projection of the new thread.
        summary: crate::ThreadSummary,
    },
    /// A thread moved to another harness.
    ///
    /// `dropped` names the settings the new harness does not offer, so the
    /// client can say what no longer applies.
    ThreadSwitched {
        /// The thread after the switch.
        summary: ThreadSummary,
        /// Settings the new harness could not keep.
        #[serde(default)]
        dropped: Vec<crate::DroppedSetting>,
    },
    /// A user message was appended to a thread.
    MessageAccepted {
        /// Thread that accepted the message.
        thread_id: ThreadId,
        /// Turn the message belongs to (the running turn when it was queued).
        turn_id: TurnId,
        /// Durable daemon-global sequence of the last event written for it.
        #[ts(type = "number")]
        seq: u64,
        /// The queued message this send created, when it waits for a turn.
        ///
        /// A client removes its optimistic row and shows the durable queue row
        /// instead; a steered or immediately started message is in the
        /// transcript and has no queued id.
        #[serde(default)]
        #[ts(optional)]
        queued_message_id: Option<crate::ids::QueuedMessageId>,
        /// Whether the text reached the turn without its transcript row being
        /// recorded.
        ///
        /// A steer is delivered into the running turn before the daemon can
        /// record its user row. If that write fails the harness already has the
        /// text, so the send is reported as delivered: a client shows it and
        /// does not resend it, because a resend would put the same words into
        /// the turn twice.
        #[serde(default)]
        unrecorded: bool,
        /// A steer the agent has not read yet (ADR-183).
        ///
        /// The transport took it, and the agent reads it at its next step:
        /// `queued_message_id` names the row that shows it until then. The
        /// row leaves the queue when the agent reads it into the turn, or
        /// moves to the front if the agent declines it. It is not a fallback
        /// to the queue. Older daemons never set it.
        #[serde(default)]
        steer_pending: bool,
    },
    /// A thread's queue changed.
    ///
    /// `queued` is one bounded page (see [`crate::common::queue_page`]),
    /// starting at the first message; `total` is the whole queue's length.
    QueueUpdated {
        /// Thread whose queue changed.
        thread_id: ThreadId,
        /// The queue after the change, oldest first, bounded.
        queued: Vec<crate::common::QueuedMessage>,
        /// How many messages wait in total.
        total: u32,
        /// The revision this page came from; see
        /// [`crate::ThreadSummary::queue_revision`].
        #[ts(type = "number")]
        revision: u64,
        /// Durable daemon-global sequence of the summary event.
        #[ts(type = "number")]
        seq: u64,
        /// The harness declined the steer this request asked for, and the
        /// message is first in the queue instead (ADR-183). Older daemons
        /// answered that with a conflict error.
        #[serde(default)]
        steer_declined: bool,
    },
    /// One page of a thread's queue.
    ThreadQueue {
        /// Thread whose queue was read.
        thread_id: ThreadId,
        /// Messages from `offset`, in queue order, bounded by the frame limit.
        queued: Vec<crate::common::QueuedMessage>,
        /// How many messages wait in total.
        total: u32,
        /// Index of the first message in the next page.
        next_offset: u32,
        /// The revision this page came from; see
        /// [`crate::ThreadSummary::queue_revision`].
        #[ts(type = "number")]
        revision: u64,
    },
    /// A thread was rewound to before one of its prompts.
    Rewound {
        /// The prompt to put back in the composer.
        prompt: crate::RewoundPrompt,
    },
    /// What rewinding one prompt would really do.
    RewindPlan {
        /// The planned method and whether file restore is available.
        plan: crate::RewindPlan,
    },
    /// The home-screen widgets, answering `HomeWidgets` (ADR-276).
    HomeWidgets {
        /// The whole list.
        view: crate::home_widgets::HomeWidgetsView,
    },
    /// The computer's speech models, answering `LocalSpeech`.
    LocalSpeech {
        /// The models, the choice and any download.
        view: crate::local_speech::LocalSpeechView,
    },
    /// A project's other folders, answering `ProjectFolders` (ADR-278).
    ProjectFolders {
        /// The whole list.
        view: crate::project_folders::ProjectFoldersView,
    },
    /// A project's spellings and the cleanup model, answering `VoiceWords`
    /// (ADR-282).
    VoiceWords {
        /// The words as they are now.
        view: crate::voice_words::VoiceWordsView,
    },
    /// This machine's free memory and CPU (`GetMachineCapacity`).
    MachineCapacity {
        /// The last sample; absent until the first one, or while the machine
        /// cannot be read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        capacity: Option<crate::MachineCapacity>,
    },
    /// This computer's look after a `SetMachineAppearance` (ADR-150).
    MachineAppearance {
        /// What is saved now.
        appearance: crate::MachineAppearance,
    },
    /// Whether this computer can read `op://` references (ADR-151).
    SecretsStatus {
        /// What the daemon found.
        status: crate::SecretsStatus,
    },
    /// Whether one `op://` reference could be read; never its value.
    SecretReferenceChecked {
        /// The outcome.
        check: crate::SecretReferenceCheck,
    },
    /// This machine's Labs switch for git actions.
    GitSettings {
        /// The saved settings.
        settings: crate::git_actions::GitSettings,
    },
    /// This machine's Labs switches for rewinding.
    RewindSettings {
        /// Current settings.
        settings: crate::RewindSettings,
    },
    /// This machine's Labs switch for compaction checkpoints (ADR-245).
    CompactionSettings {
        /// Current settings.
        settings: crate::CompactionSettings,
    },
    /// A compaction was asked for (ADR-245).
    CompactStarted {
        /// Thread.
        thread_id: ThreadId,
        /// `harness`: the harness compacts in place (queued like a message);
        /// `rein`: the next message starts a fresh session with the
        /// checkpoint.
        owner: crate::CompactionOwner,
    },
    /// A terminal was opened.
    TerminalOpened {
        /// The new terminal, including its effective size.
        terminal: TerminalInfo,
    },
    /// A viewer attached to a terminal.
    TerminalAttached {
        /// The terminal as the viewer sees it.
        terminal: TerminalInfo,
        /// ANSI that recreates the screen and scrollback on a fresh grid.
        snapshot: String,
        /// Last output sequence already contained in `snapshot`.
        #[ts(type = "number")]
        start_seq: u64,
        /// Binary snapshot parts at `start_seq` follow instead of inline ANSI.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        snapshot_follows: bool,
    },
    /// Shells installed on the host, default first.
    TerminalShells {
        /// Detected shells; the first one has `default` set.
        shells: Vec<TerminalShell>,
    },
    /// Terminals owned by the daemon, oldest first.
    Terminals {
        /// Matching terminals.
        terminals: Vec<TerminalInfo>,
    },
    /// One directory listing for IDE mode.
    FsListing {
        /// The listing.
        listing: crate::fs::FsListing,
    },
    /// One file read for IDE mode.
    FsFile {
        /// The file and its etag.
        file: crate::fs::FsFileContent,
    },
    /// A write completed or lost the etag race.
    FsWritten {
        /// Result, including any conflict payload.
        result: crate::fs::FsWriteResult,
    },
    /// A path was created.
    FsEntryCreated {
        /// The new entry.
        entry: crate::fs::FileEntry,
    },
    /// A path was moved into the trash directory.
    FsDeleted {
        /// Trash id and destination.
        result: crate::fs::FsDeleteResult,
    },
    /// A path was restored from the trash directory.
    FsRestored {
        /// Workspace-relative path that is back on disk.
        path: String,
    },
    /// Files whose path matches `FsFindFiles`, best match first (ADR-256).
    FsFiles {
        /// Workspace-relative paths.
        paths: Vec<String>,
        /// More files match than `paths` holds, or the workspace has more
        /// files than the daemon looks at.
        truncated: bool,
        /// A scan is in progress. Repeat the current query until this clears.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        scanning: Option<bool>,
    },
    /// A file's bytes follow as binary `blob_chunk` frames (ADR-256).
    ///
    /// Exactly `size` bytes arrive, in order. An empty chunk before that ends
    /// the stream early: the file could not be read to its end.
    FsDownload {
        /// The file's own name.
        name: String,
        /// Number of bytes that will follow on this stream.
        #[ts(type = "number")]
        size: u64,
        /// Binary stream id the client should collect.
        #[ts(type = "number")]
        stream_id: u32,
    },
    /// Search started; results follow as `fs_search_batch` events.
    FsSearchStarted {
        /// Correlation id for the batches.
        search_id: String,
    },
    /// The connection is now watching this workspace.
    FsWatching {
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative paths being watched; empty means the whole tree.
        paths: Vec<String>,
    },
    /// Both sides of one diff.
    FsDiff {
        /// The diff.
        diff: crate::fs::FsDiff,
    },
    /// The files one agent turn touched.
    FsTurnChanges {
        /// Turn change set.
        changes: crate::fs::FsTurnChanges,
    },
    /// The files a branch or commit range changed.
    FsDiffFiles {
        /// File list.
        files: crate::fs::FsDiffFiles,
    },
    /// The newest commits in the branch comparison.
    FsDiffCommits {
        /// Commit list.
        commits: crate::fs::FsDiffCommitList,
    },
    /// Branch names a diff can be compared against.
    FsBranches {
        /// Branch list.
        branches: crate::fs::FsBranchList,
    },
    /// The skill registry and the per-harness install matrix.
    Skills {
        /// Inventory the Skills screen renders.
        inventory: crate::skills::SkillInventory,
    },
    /// One skill and its canonical manifest.
    SkillDetail {
        /// Summary and manifest.
        detail: crate::skills::SkillDetail,
    },
    /// A skill was added or updated.
    SkillAdded {
        /// New registry row.
        skill: crate::skills::SkillSummary,
    },
    /// Unresolved skill conflicts.
    SkillConflicts {
        /// Conflicts the user can settle.
        conflicts: Vec<crate::skills::SkillConflict>,
    },
    /// Preview of an import scan.
    SkillsImportPreview {
        /// Candidates and conflict counts.
        preview: crate::skills::SkillImportPreview,
    },
    /// The skill folders managed mode would move aside.
    SkillsManagedPreview {
        /// Folders rein does not manage yet.
        preview: crate::skills::SkillManagedPreview,
    },
    /// A diff between two skill versions.
    SkillDiff {
        /// Changed files.
        diff: crate::skills::SkillDiff,
    },
    /// The skills a skills.sh package offers.
    SkillsPackage {
        /// Package that was listed.
        package: String,
        /// Its skills, in the package's order.
        skills: Vec<crate::skills::SkillPackageEntry>,
    },
    /// Skills installed from a skills.sh package.
    SkillsPackageAdded {
        /// The skills now in rein.
        skills: Vec<crate::skills::SkillSummary>,
        /// What installed them.
        tool: crate::skills::SkillPackageTool,
    },
    /// Result of the latest sync.
    SkillSyncStatus {
        /// State, counters and conflicts.
        status: crate::skills::SkillSyncStatus,
    },
    /// An upload stream is ready for binary chunks.
    UploadStarted {
        /// Opaque upload id and its binary stream id.
        upload: UploadTicket,
    },
    /// An upload was committed and the blob is now addressable.
    UploadCommitted {
        /// Metadata of the committed (or deduplicated) blob.
        blob: BlobInfo,
    },
    /// Resumable progress of one upload.
    UploadStatus {
        /// Received bytes and commit state.
        upload: UploadState,
    },
    /// A blob stream follows as binary `blob_chunk` frames.
    Blob {
        /// Metadata and the binary stream id to collect.
        download: BlobDownload,
    },
    /// The answer to `ResolveMessageImage`.
    MessageImage {
        /// The stored copy, or why there is none.
        image: MessageImage,
    },
    /// Stored CLIProxyAPI profiles, without secrets.
    ProxyProfiles {
        /// Every profile, default first.
        profiles: Vec<crate::proxy::ProxyProfile>,
    },
    /// One profile was added or updated.
    ProxyProfile {
        /// The profile as clients may see it.
        profile: crate::proxy::ProxyProfile,
    },
    /// A profile capability test finished.
    ProxyTested {
        /// The capabilities and diagnostics.
        report: crate::proxy::ProxyTestReport,
    },
    /// One profile's model catalogue.
    ProxyModels {
        /// The catalogue.
        catalog: crate::proxy::ProxyModelCatalog,
    },
    /// One profile's credential health.
    ProxyLimits {
        /// The health snapshot.
        limits: crate::proxy::ProxyLimits,
    },
    /// Which sessions an override change restarted.
    ProxyApplied {
        /// Threads whose live harness session was dropped. Each starts a new
        /// one on its next message.
        restarted: Vec<crate::ThreadId>,
        /// The subset that had a running turn, which was interrupted.
        interrupted: Vec<crate::ThreadId>,
    },
    /// A failover candidate, or `None` when the proxy has no other model.
    ProxyFailover {
        /// The chosen candidate.
        choice: Option<crate::proxy::ProxyFailoverChoice>,
    },
    /// Configured forge accounts and per-forge capabilities.
    ForgeAccounts {
        /// Accounts on this daemon.
        accounts: Vec<crate::forge::ForgeAccount>,
        /// Capability rows, one per supported forge.
        capabilities: Vec<crate::forge::ForgeCapabilityEntry>,
        /// What Linear's issue tracker can do. Linear is not a forge and never
        /// appeared in `capabilities`, so it travels separately: a client
        /// built before this field simply ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linear: Option<crate::forge::ForgeCapabilities>,
    },
    /// A forge account was validated and stored.
    ForgeAccount {
        /// Public account metadata (never the token).
        account: crate::forge::ForgeAccount,
    },
    /// A started GitHub device authorization.
    ForgeDeviceFlow {
        /// Short code, verification URL and poll id.
        flow: crate::forge::ForgeDeviceFlow,
    },
    /// The state of one device authorization poll.
    ForgeDeviceFlowStatus {
        /// Pending, slow down, complete or terminal.
        status: crate::forge::ForgeDeviceFlowStatus,
    },
    /// Forge repositories detected in a workspace.
    ForgeRepos {
        /// Detected remotes, preferred remote first.
        repos: Vec<crate::forge::ForgeRemote>,
    },
    /// One page of pull requests.
    ForgePrs {
        /// Matching PRs.
        prs: Vec<crate::forge::ForgePrSummary>,
        /// Page number returned.
        page: u32,
        /// Another page exists.
        has_more: bool,
    },
    /// What the forge says about one repository.
    ForgeRepoInfo {
        /// The answer.
        info: crate::forge::ForgeRepoInfo,
    },
    /// One pull request.
    ForgePr {
        /// Detail.
        pr: crate::forge::ForgePullRequest,
    },
    /// One page of a pull request diff.
    ForgeDiff {
        /// Files and pagination state.
        diff: crate::forge::ForgeDiffPage,
    },
    /// PR comments, review threads and reviews.
    ForgeComments {
        /// Conversation page.
        page: crate::forge::ForgeCommentPage,
    },
    /// PR checks and their aggregate state.
    ForgeChecks {
        /// Checks snapshot.
        checks: crate::forge::ForgeChecks,
    },
    /// A PR's commits.
    ForgeCommits {
        /// The commits, oldest first.
        commits: crate::forge::ForgeCommits,
    },
    /// What can be done to a PR now.
    ForgePrLifecycle {
        /// The actions and their options.
        lifecycle: crate::pull_request_actions::ForgePrLifecycle,
    },
    /// A PR lifecycle action was performed.
    ForgePrLifecycleApplied {
        /// What it did.
        outcome: crate::pull_request_actions::ForgePrActionOutcome,
    },
    /// What can be done to a PR's discussion now.
    ForgePrReviewTools {
        /// Permissions, reactions, reviewers and verdicts.
        tools: crate::pull_request_review::ForgePrReviewTools,
    },
    /// Reviewers or labels a PR can get.
    ForgePrChoices {
        /// The list that was asked for; the other one is empty.
        choices: crate::pull_request_review::ForgePrChoices,
    },
    /// A PR's discussion was changed.
    ForgePrWritten {
        /// What the change did.
        written: crate::pull_request_review::ForgePrWritten,
    },
    /// The CI artifacts of one commit of a PR.
    ForgePrArtifacts {
        /// The artifacts and their commit.
        artifacts: crate::pull_request_artifacts::ForgeArtifacts,
    },
    /// The files in one artifact.
    ForgePrArtifactContents {
        /// The files.
        contents: crate::pull_request_artifacts::ForgeArtifactContents,
    },
    /// One part of a file in an artifact.
    ForgePrArtifactChunk {
        /// The part.
        chunk: crate::pull_request_artifacts::ForgeArtifactChunk,
    },
    /// The stack a PR belongs to.
    ForgePrStack {
        /// The stack.
        stack: crate::pull_request_stacks::ForgePrStack,
    },
    /// A stack was restacked, or its bottom layers merged.
    ForgePrStackChanged {
        /// What happened to each layer.
        outcome: crate::pull_request_stacks::ForgeStackOutcome,
    },
    /// A general comment was posted.
    ForgeCommentPosted {
        /// The new comment.
        comment: crate::forge::ForgeComment,
    },
    /// A review-thread reply was posted.
    ForgeReviewCommentPosted {
        /// The new review comment.
        comment: crate::forge::ForgeReviewComment,
    },
    /// What the account can do on a pull request.
    ForgePrActions {
        /// The answer, read now.
        actions: crate::forge::ForgePrActions,
    },
    /// An action on a pull request went through.
    ForgePrActed {
        /// The pull request after it; `None` when that read failed.
        pr: Option<crate::forge::ForgePullRequest>,
        /// Something the person should know about it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        notice: Option<crate::forge::ForgePrNotice>,
    },
    /// A pull request was opened.
    ForgePrOpened {
        /// The new PR.
        pr: crate::forge::ForgePullRequest,
    },
    /// One page of forge issues.
    ForgeIssues {
        /// Matching issues.
        issues: Vec<crate::issues::ForgeIssueSummary>,
        /// Page number returned.
        page: u32,
        /// Another page exists.
        has_more: bool,
        /// The local checkout does not own the repository, so writes are off.
        read_only: bool,
    },
    /// One forge issue.
    ForgeIssue {
        /// Detail.
        issue: crate::issues::ForgeIssue,
        /// The local checkout does not own the repository, so writes are off.
        read_only: bool,
    },
    /// One forge issue's comments.
    ForgeIssueComments {
        /// Comments page.
        page: crate::issues::ForgeIssueCommentPage,
    },
    /// A comment was posted on a forge issue.
    ForgeIssueCommentPosted {
        /// The new comment.
        comment: crate::issues::ForgeIssueComment,
    },
    /// This computer's saved issue filters, in name order.
    IssueFilters {
        /// Filters.
        filters: Vec<crate::issues::SavedIssueFilter>,
    },
    /// Connected Linear workspaces.
    LinearAccounts {
        /// Connections, oldest first.
        accounts: Vec<crate::issues::LinearAccount>,
    },
    /// Teams exposed by one Linear workspace.
    LinearTeams {
        /// Teams.
        teams: Vec<crate::issues::LinearTeam>,
    },
    /// The Linear team attached to each project.
    LinearProjectTeams {
        /// Mappings.
        teams: Vec<crate::issues::LinearProjectTeam>,
    },
    /// One page of Linear issues.
    LinearIssues {
        /// Matching issues.
        issues: Vec<crate::issues::LinearIssueSummary>,
        /// Cursor for the next page.
        next_cursor: Option<String>,
        /// The local checkout does not own the project, so writes are off.
        read_only: bool,
        /// The account and team this page was read from. Absent from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        from: Option<crate::issues::LinearTeamChoice>,
    },
    /// One Linear issue with its comments.
    LinearIssue {
        /// Detail.
        issue: crate::issues::LinearIssue,
        /// The issue's team is not attached to a project here, so writes are off.
        read_only: bool,
    },
    /// A comment was posted on a Linear issue.
    LinearIssueCommentPosted {
        /// The new comment.
        comment: crate::issues::LinearIssueComment,
    },
    /// Connected Jira Cloud accounts. Only a daemon that supports Jira answers
    /// with this, so the capabilities travel here.
    JiraAccounts {
        /// Connections, oldest first.
        accounts: Vec<crate::jira::JiraAccount>,
        /// What Jira's tracker can do.
        capabilities: crate::issues::ForgeIssueCapabilities,
    },
    /// Jira projects one connection can browse.
    JiraProjects {
        /// Projects, by key.
        projects: Vec<crate::jira::JiraProject>,
        /// The site has more projects than were read.
        has_more: bool,
    },
    /// The Jira project attached to each rein project.
    JiraProjectBindings {
        /// Bindings.
        bindings: Vec<crate::jira::JiraProjectBinding>,
    },
    /// Issue types a new Jira issue can have.
    JiraIssueTypes {
        /// Types, in Jira's order.
        types: Vec<crate::jira::JiraIssueType>,
    },
    /// One page of Jira issues.
    JiraIssues {
        /// Matching issues.
        issues: Vec<crate::jira::JiraIssueSummary>,
        /// Cursor for the next page.
        next_cursor: Option<String>,
        /// The project is no longer on this computer, so writes are off.
        read_only: bool,
        /// The account and project this page was read from. Absent from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        from: Option<crate::jira::JiraProjectChoice>,
    },
    /// One Jira issue with its comments and workflow moves.
    JiraIssue {
        /// Detail.
        issue: crate::jira::JiraIssue,
        /// The issue's Jira project is not attached to a project here, so
        /// writes are off.
        read_only: bool,
    },
    /// A comment was posted on a Jira issue.
    JiraIssueCommentPosted {
        /// The new comment, with the visibility Jira confirmed.
        comment: crate::jira::JiraIssueComment,
    },
    /// One thread's linked issues, with their latest tracker state.
    ThreadIssues {
        /// Thread the links belong to.
        thread_id: crate::ThreadId,
        /// Linked issues, oldest link first.
        issues: Vec<crate::issues::ThreadIssue>,
    },
    /// One linked issue after a link change.
    ThreadIssue {
        /// The link and its latest state.
        issue: crate::issues::ThreadIssue,
    },
    /// The thread workspace's git state.
    GitStatus {
        /// Branch, upstream, counts and paths.
        status: crate::git_actions::GitThreadStatus,
    },
    /// A commit was created.
    GitCommitted {
        /// The commit, and the fresh status after it.
        result: crate::git_actions::GitCommitResult,
    },
    /// A branch was pushed.
    GitPushed {
        /// The branch, its upstream and the fresh status.
        result: crate::git_actions::GitPushResult,
    },
    /// A generated commit message. Empty when generation is off and the
    /// request asked for no fallback.
    GeneratedCommitMessage {
        /// The message: a model's, plain words from the change (`fallback`),
        /// or an empty string when the mode is Off and no fallback was asked.
        message: String,
        /// The message was written from the change, not by a model, because
        /// the request asked for a fallback and no model could write it.
        /// A daemon older than the field sends nothing, which reads as false.
        #[serde(default)]
        fallback: bool,
    },
    /// Generated pull request text. Empty when generation is off and the
    /// request asked for no fallback.
    GeneratedPullRequestText {
        /// One-line title.
        title: String,
        /// Markdown body.
        body: String,
        /// The text was written from the branch's commits, not by a model.
        /// A daemon older than the field sends nothing, which reads as false.
        #[serde(default)]
        fallback: bool,
    },
    /// A PR context block was handed to a thread.
    ForgeHandoff {
        /// Thread, turn and the exact markdown sent.
        handoff: crate::forge::ForgeHandoff,
    },
    /// One thread's linked pull requests, with their latest forge state.
    ThreadPullRequests {
        /// Thread the links belong to.
        thread_id: crate::ThreadId,
        /// Linked PRs, oldest link first.
        pulls: Vec<crate::forge::ThreadPullRequest>,
    },
    /// One linked pull request after a link or watch change.
    ThreadPullRequest {
        /// The link and its latest state.
        pull: crate::forge::ThreadPullRequest,
    },
    /// Threads that link to one pull request.
    PrThreads {
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Linking threads.
        threads: Vec<crate::forge::PrLinkedThread>,
    },
    /// MCP servers known to this daemon, with the status of each (ADR-006).
    McpServers {
        /// Servers in configuration order.
        servers: Vec<crate::mcp::McpServerView>,
    },
    /// One MCP server after a mutation.
    McpServer {
        /// Current view.
        server: crate::mcp::McpServerView,
    },
    /// A sign-in to an MCP server, waiting for the person (ADR-265).
    McpSignIn {
        /// The page to open and where it leads back to.
        sign_in: crate::mcp::McpSignIn,
    },
    /// Preview of a harness's native MCP configuration.
    McpImportPreview {
        /// Entries and conflicts; nothing was written.
        preview: crate::mcp::McpImportPreview,
    },
    /// Tools one server exposes through the hub.
    McpTools {
        /// Server name.
        server: String,
        /// Qualified tools.
        tools: Vec<crate::mcp::McpToolInfo>,
    },
    /// Result of one diagnostic tool call.
    McpCall {
        /// Flattened result.
        result: crate::mcp::McpTestCallResult,
    },
    /// One part of an MCP App's document (ADR-149).
    McpAppDocument {
        /// The part and what the document declares.
        document: crate::mcp::McpAppDocument,
    },
    /// What an app may do with one tool (ADR-149).
    McpAppTool {
        /// Callability and read-only hint.
        info: crate::mcp::McpAppToolInfo,
    },
    /// An app's tool call result, as the MCP `CallToolResult` (ADR-149).
    McpAppToolResult {
        /// `CallToolResult` JSON.
        #[ts(type = "unknown")]
        result: serde_json::Value,
    },
    /// An app's resource read, as the MCP `resources/read` contents (ADR-149).
    McpAppResource {
        /// `contents` array.
        #[ts(type = "unknown[]")]
        contents: Vec<serde_json::Value>,
    },
    /// Remote tool calls waiting for the owner's decision (ADR-037).
    McpApprovals {
        /// Pending requests, oldest first.
        approvals: Vec<crate::mcp::McpShareApproval>,
    },
    /// Where MCP sync stands (ADR-136).
    McpSyncStatus {
        /// Status and conflicts.
        status: crate::mcp_sync::McpSyncStatus,
    },
    /// Outside agents connected through OAuth, and the URL they use.
    OutsideAgents {
        /// Connected agents, newest first.
        agents: Vec<crate::mcp::OutsideAgentView>,
        /// Streamable-HTTP MCP endpoint an outside agent connects to.
        mcp_url: String,
    },
    /// The machine-wide outside-agent Labs switch.
    OutsideAgentSettings {
        /// Whether outside-agent access is on.
        settings: crate::mcp::OutsideAgentSettings,
    },
    /// rein's own tools and their per-harness switches.
    AgentTools {
        /// Current settings.
        settings: crate::mcp::AgentToolSettings,
    },
    /// Outside-agent sign-ins waiting for the person's decision.
    OutsideAgentSignIns {
        /// Waiting sign-ins, oldest first.
        sign_ins: Vec<crate::mcp::OutsideAgentSignIn>,
    },
    /// Aggregated usage from the durable ledger.
    UsageReport {
        /// The report.
        report: crate::usage::UsageReport,
    },
    /// Known limits and the auto-resume policy.
    Limits {
        /// Limits and policy.
        report: crate::usage::LimitsReport,
    },
    /// How much is left on every account this host's harnesses use.
    AccountLimits {
        /// Sources and their accounts.
        report: crate::usage::AccountLimitsReport,
    },
    /// This machine's account-limit settings.
    AccountLimitsSettings {
        /// Current settings.
        settings: crate::usage::AccountLimitsSettings,
        /// Whether this connection may change them (it holds `admin`
        /// scope). An older daemon omits it.
        #[serde(default = "editable_by_default")]
        #[ts(as = "Option<bool>", optional)]
        editable: bool,
    },
    /// This machine's custom model prices.
    UsagePrices {
        /// Prices and the models they can apply to.
        prices: crate::usage::UsagePrices,
        /// In the answer to `SetHiddenUsageModels`: the models whose setting
        /// that change actually changed (one already hidden is not), so an
        /// Undo reverses only those. Absent from every other answer and from
        /// a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, as = "Option<Vec<String>>")]
        changed: Option<Vec<String>>,
        /// In the answer to `SetHiddenUsageModels` that hid a model: this
        /// hide's mark, which an Undo sends back as `hidden_by`. Absent from
        /// every other answer and from a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, as = "Option<String>")]
        mark: Option<String>,
    },
    /// The answer to `SetUsageModelMerges`: the saved settings and what the
    /// change did to each model whose row it changed, read in the same step
    /// as the save.
    UsageModelMerges {
        /// Prices, hidden models and merges as saved.
        prices: crate::usage::UsagePrices,
        /// Each model whose row changed (rows dissolved or joined by the
        /// daemon's rules included), with its row before and after.
        changed: std::collections::BTreeMap<String, crate::usage::ModelMergeChange>,
    },
    /// Persisted schedules and limit history.
    Resets {
        /// Schedules and history.
        resets: crate::usage::Resets,
    },
    /// Where a limit-hit thread could fail over to.
    FailoverOptions {
        /// The default and the alternatives.
        options: crate::usage::FailoverOptions,
    },
    /// Devices awaiting short-authentication-string confirmation.
    PairingConfirmations {
        /// Newest first. An entry stays until the host confirms or rejects it.
        confirmations: Vec<crate::connect::PairingConfirmation>,
    },
    /// The daemon's own link to rein-connect.
    RelayStatus {
        /// Where the link stands.
        status: crate::RelayLinkStatus,
    },
    /// What `StartConnectSignIn` did (ADR-096).
    ConnectSignIn {
        /// Started, already signed in, or signed in elsewhere.
        sign_in: crate::ConnectSignInOutcome,
    },
    /// The daemon's dedicated network listener and what a device would dial.
    NetworkAccess {
        /// Whether the persisted setting is on. A bind failure leaves this
        /// true and reports `error`.
        enabled: bool,
        /// Whether a socket is bound and serving right now.
        listening: bool,
        /// Port the listener uses: the bound port, or the configured one while
        /// it is off.
        port: u16,
        /// `host:port` candidates, most preferred first. Empty while the
        /// listener is off.
        addresses: Vec<String>,
        /// Why the listener could not bind, when it could not.
        error: Option<String>,
    },
    /// Devices paired directly with this computer.
    DirectDevices {
        /// Most recently paired first.
        devices: Vec<DirectDevice>,
    },
    /// A one-time direct pairing QR and its advertised candidates.
    DirectPairingOffer {
        /// `rein://pair?...` payload to render as a QR.
        uri: String,
        /// Expiry, Unix seconds.
        #[ts(type = "number")]
        expires_at: i64,
        /// `host:port` candidates the payload carries.
        addresses: Vec<String>,
        /// Scopes the paired device will hold.
        scopes: Vec<crate::connect::PairScope>,
    },
    /// A schedule was armed, moved or cleared.
    ResumeChanged {
        /// The current schedule, or `None` when none remains.
        schedule: Option<crate::usage::ResumeSchedule>,
    },
    /// One of the harness's own subagents' transcript (ADR-156).
    NativeSubagentTranscript {
        /// What it did.
        transcript: crate::NativeSubagentTranscript,
    },
    /// Subagent children of one parent (or the whole daemon).
    Subagents {
        /// Matching subagents, newest first.
        subagents: Vec<SubagentView>,
    },
    /// One subagent after a spawn or a cancel.
    Subagent {
        /// Current view.
        subagent: SubagentView,
    },
    /// One instruction layer (ADR-242).
    InstructionLayer {
        /// The layer.
        layer: crate::instructions::InstructionLayer,
    },
    /// What an instruction save did.
    InstructionPut {
        /// Saved, stale or refused.
        outcome: crate::instructions::InstructionPutOutcome,
    },
    /// A layer's saved versions, newest first.
    InstructionHistory {
        /// The versions.
        revisions: Vec<crate::instructions::InstructionRevision>,
    },
    /// What a harness receives in a project.
    InstructionsEffective {
        /// The blocks and how they are sent.
        view: crate::instructions::EffectiveInstructions,
    },
    /// Vault sync on a computer (ADR-249).
    VaultStatus {
        /// Where it stands.
        status: crate::vault_status::VaultStatus,
    },
    /// A layer's conflicted draft, if one is kept (ADR-249).
    VaultDraft {
        /// The draft; `None` when there is none.
        draft: Option<crate::vault_status::VaultDraft>,
    },
    /// One memory after a read or a change.
    MemoryItem {
        /// The memory.
        memory: crate::memory::Memory,
    },
    /// One page of memories.
    MemoryPage {
        /// The page.
        page: crate::memory::MemoryPage,
    },
    /// A memory's stored versions, newest first.
    MemoryRevisions {
        /// The memory.
        id: crate::memory::MemoryId,
        /// Its revisions.
        revisions: Vec<crate::memory::MemoryRevision>,
    },
    /// What memory did in one thread.
    MemoryThread {
        /// The view.
        thread: crate::memory::MemoryThreadView,
    },
    /// Memory settings and known projects.
    MemorySettings {
        /// The settings.
        settings: crate::memory::MemorySettingsView,
    },
    /// A project identity action was applied (ADR-247).
    MemoryProject {
        /// What it did, and the settings after it.
        outcome: crate::memory_identity::MemoryProjectOutcome,
    },
    /// A memory-as-text answer: Markdown, an apply, an export, an import or
    /// a prompt preview (ADR-240, text form).
    MemoryText {
        /// What it answered.
        outcome: crate::memory_text::MemoryTextOutcome,
    },
    /// Memory counts and storage.
    MemoryStats {
        /// The stats.
        stats: crate::memory::MemoryStats,
    },
    /// Every memory, for a download.
    MemoryExport {
        /// The export.
        export: crate::memory::MemoryExport,
    },
    /// Memories were deleted.
    MemoryDeleted {
        /// How many.
        count: u32,
    },
    /// The live threads that hold a memory (ADR-243).
    MemoryDeliveries {
        /// The threads.
        deliveries: crate::memory::MemoryDeliveries,
    },
    /// What Start them fresh did (ADR-243).
    MemoryStartedFresh {
        /// Started and skipped threads.
        result: crate::memory::MemoryStartedFresh,
    },
    /// A note was marked not relevant to a thread.
    MemoryFeedback {
        /// The memory.
        id: crate::memory::MemoryId,
    },
    /// The workflow Labs switch and folder (ADR-152).
    WorkflowSettings {
        /// The settings.
        settings: crate::workflows::WorkflowSettingsView,
    },
    /// Every workflow definition file.
    WorkflowDefinitions {
        /// One per file, sorted by name.
        definitions: Vec<crate::workflows::WorkflowDefinition>,
    },
    /// Workflow runs, newest first.
    WorkflowRuns {
        /// The runs.
        runs: Vec<crate::workflows::WorkflowRunSummary>,
    },
    /// One workflow run with its steps.
    WorkflowRun {
        /// The run.
        run: crate::workflows::WorkflowRunDetail,
    },
    /// Every open workflow question, oldest first.
    WorkflowAsks {
        /// The questions.
        asks: Vec<crate::workflows::WorkflowAsk>,
    },
    /// A workflow's secret webhook path, for an admin.
    WorkflowWebhookUrl {
        /// The workflow.
        workflow: String,
        /// The path, beginning with `/webhooks/workflows/`.
        path: String,
    },
    /// Harness CLIs on this host and their available updates.
    HarnessVersions {
        /// One row per harness, in stable order.
        harnesses: Vec<crate::HarnessVersionInfo>,
        /// Harness installs and updates running or waiting on this machine
        /// now, whoever started them (ADR-161): a client about to restart
        /// rein here checks it. Absent from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        installs_running: Option<u32>,
    },
    /// Answer to `HoldInstallsForRestart` (ADR-161).
    InstallHold {
        /// Whether this machine is now closed to new installs and updates.
        held: bool,
        /// The installs and updates running or waiting that refused it.
        installs_running: u32,
    },
    /// Each harness and how far it is set up (ADR-116).
    HarnessSetup {
        /// One row per harness, in stable order.
        harnesses: Vec<crate::HarnessSetupInfo>,
    },
    /// Local ACP agents configured on this daemon.
    AcpAgents {
        /// Configured agents, in creation order.
        agents: Vec<crate::AcpAgent>,
    },
    /// One configured ACP agent after an add or update.
    AcpAgent {
        /// The stored agent with its installation facts.
        agent: crate::AcpAgent,
    },
    /// One configured ACP agent's writable configuration.
    ///
    /// Only the admin-scoped get request returns this shape, because `env`
    /// carries real values.
    AcpAgentSpec {
        /// Configuration exactly as stored.
        agent: crate::AcpAgentSpec,
    },
    /// What one configured ACP agent advertises.
    AcpAgentProbe {
        /// The probe result.
        probe: crate::AcpAgentProbe,
    },
    /// The agents rein knows by name, as this host has them.
    ProviderCatalog {
        /// In the order Settings shows them.
        providers: Vec<crate::ProviderCatalogEntry>,
    },
    /// The public ACP registry, as it applies to this host.
    AcpRegistry {
        /// Listed agents, by name.
        agents: Vec<crate::AcpRegistryAgent>,
    },
    /// What installing one registry agent would do.
    AcpRegistryPlan {
        /// The plan to confirm.
        plan: crate::AcpRegistryPlan,
    },
    /// Tracked git worktrees.
    Worktrees {
        /// Active first, then orphaned, then settled; newest first within each.
        worktrees: Vec<crate::TrackedWorktree>,
    },
    /// The outcome of [`crate::ClientRequest::ClearWorktrees`].
    WorktreesCleared {
        /// Paths removed.
        removed: Vec<String>,
        /// Paths left in place, with reasons.
        skipped: Vec<crate::SkippedWorktree>,
        /// The fresh list after clearing.
        worktrees: Vec<crate::TrackedWorktree>,
    },
    /// This machine's settings for new thread worktrees.
    WorktreeSettings {
        /// Current settings, as saved.
        settings: crate::WorktreeSettings,
    },
    /// What the automatic worktree cleanup did (ADR-267).
    WorktreeCleanup {
        /// The latest removals, and what the last check kept.
        report: crate::WorktreeCleanupReport,
    },
    /// This machine's auto-settle settings (ADR-056).
    ThreadLifecycleSettings {
        /// Current settings, as saved.
        settings: crate::ThreadLifecycleSettings,
    },
    /// The space this machine's thread history takes (ADR-263).
    JournalSpace {
        /// As it is now.
        space: crate::JournalSpace,
    },
    /// This machine's switch for sending agent alerts to a phone.
    AgentAlertSettings {
        /// Current settings, as saved.
        settings: crate::AgentAlertSettings,
    },
    /// Registered projects on one host, oldest first.
    Projects {
        /// Projects.
        projects: Vec<crate::projects::Project>,
    },
    /// One project after it was added or renamed.
    Project {
        /// The project.
        project: crate::projects::Project,
    },
    /// One background clone.
    ProjectClone {
        /// The clone's current state.
        clone: crate::projects::ProjectClone,
    },
    /// The background clones a host knows about.
    ProjectClones {
        /// Running clones and recently ended ones, oldest first.
        clones: Vec<crate::projects::ProjectClone>,
    },
    /// Where cloned repositories go on a host.
    ProjectSettings {
        /// The settings.
        settings: crate::projects::ProjectSettings,
    },
    /// A folder's `rein.json` and the settings it resolves to (ADR-147).
    ProjectConfig {
        /// The view.
        view: crate::ProjectConfigView,
    },
    /// This computer's settings for every project's `rein.json` settings.
    ProjectConfigDefaults {
        /// The settings.
        defaults: crate::ProjectConfigDefaults,
    },
    /// One project action run.
    ProjectActionRun {
        /// The run.
        run: crate::ProjectActionRun,
    },
    /// Recent project action runs, oldest first.
    ProjectActionRuns {
        /// The runs.
        runs: Vec<crate::ProjectActionRun>,
    },
    /// Folders inside one directory.
    Directories {
        /// The listing.
        listing: crate::projects::DirectoryListing,
    },
    /// One scan for importable conversations.
    SessionImports {
        /// What was found.
        scan: crate::import::ImportScan,
    },
    /// An import run after it was started or asked about.
    SessionImportStatus {
        /// The run, or `None` when no import has run on this daemon.
        progress: Option<crate::import::ImportProgress>,
    },
    /// Configured text generators. Keys are never included.
    TextGenerators {
        /// Generators, oldest first.
        generators: Vec<crate::text_generation::TextGenerator>,
    },
    /// One text generator after it was added or changed.
    TextGenerator {
        /// The generator.
        generator: crate::text_generation::TextGenerator,
    },
    /// The outcome of [`crate::ClientRequest::TestTextGenerator`].
    TextGeneratorTested {
        /// What the tiny prompt did.
        report: crate::text_generation::TextGeneratorTestReport,
    },
    /// Which model writes thread titles.
    TextGenerationSettings {
        /// Current settings.
        settings: crate::text_generation::TextGenerationSettings,
    },
    /// Which text generator transcribes dictation on this host.
    DictationSettings {
        /// Current settings.
        settings: crate::text_generation::DictationSettings,
    },
    /// An editable draft returned by [`crate::ClientRequest::EnhancePrompt`].
    PromptEnhanced {
        /// The rewritten prompt.
        text: String,
    },
    /// The text of one recording, from [`crate::ClientRequest::TranscribeAudio`],
    /// or a transcript cleaned up by [`crate::VoiceWordsRequest::Clean`].
    Transcription {
        /// What was said, trimmed. Empty when the recording held no speech.
        text: String,
    },
    /// Every scheduled task on this daemon, oldest first.
    Schedules {
        /// Stored tasks.
        tasks: Vec<crate::ScheduleTask>,
    },
    /// One scheduled task after a create, edit, enable/disable, run or rotate.
    ScheduleTask {
        /// The task's current state.
        task: crate::ScheduleTask,
    },
    /// One task's run history, newest first.
    ScheduleRuns {
        /// Recorded runs, at most the daemon's history bound.
        runs: Vec<crate::ScheduleRun>,
    },
    /// A webhook task's secret URL path, revealed to an admin.
    ScheduleWebhookUrl {
        /// The task the path belongs to.
        task_id: crate::ScheduleTaskId,
        /// The path to post to, absent when the task has no webhook URL.
        path: Option<String>,
    },
    /// Answer to `RenameThreadGroup` and `UngroupThreads` (ADR-145).
    ThreadGroupChanged {
        /// How many of this computer's threads changed.
        threads: u32,
    },
    /// A thread row after the owner renamed it.
    ThreadRenamed {
        /// The thread with its new title.
        summary: ThreadSummary,
    },
    /// A thread after it moved to another project, or after its chat became
    /// a project (ADR-112).
    ThreadMoved {
        /// The thread in its new place.
        summary: ThreadSummary,
    },
    /// The computers the source daemon can move to.
    ThreadMoveOptions {
        /// Matching projects and peers needing an update or opt-in.
        targets: Vec<crate::MoveTarget>,
        /// Why the source cannot be moved.
        #[serde(default)]
        reason: Option<crate::MoveFailure>,
    },
    /// Sharing state for one thread (ADR-044).
    GuestSharing {
        /// Whether links are on and the thread's live link, if any.
        sharing: crate::guest::GuestSharing,
    },
    /// The machine-wide guest-links setting.
    GuestSettings {
        /// Whether guest links may be created and used.
        settings: crate::guest::GuestSettings,
    },
    /// A subscription was accepted and the replay it asked for is finished.
    ///
    /// Every journal event at or below `replay_through` was either sent as
    /// replay or was already at or below the client's `since_seq`; anything
    /// above it is live. A client uses this boundary instead of guessing from
    /// arrival order, because events can arrive between `Hello` and this
    /// answer while still being brand new.
    Subscribed {
        /// Journal head at the moment the subscription was served.
        #[ts(type = "number")]
        replay_through: u64,
        /// The gap after `since_seq` was too long to replay (ADR-094).
        ///
        /// Sent only to a client that set `Subscribe::accepts_snapshot`. No
        /// history was sent: the client reloads its thread list and any open
        /// threads, then continues live above `replay_through`. Absent
        /// (`false`) from an older daemon, which always replays.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        snapshot_required: bool,
    },
    /// Cached model lists, one per harness (and one per configured ACP
    /// agent), in stable order.
    HarnessModels {
        /// One catalogue per requested harness or agent.
        catalogs: Vec<crate::HarnessModelCatalog>,
        /// The ids of the one requested built-in harness's cached list, for
        /// rein 1.2.0 clients that read only this flat list. Empty when no
        /// single harness was requested.
        #[serde(default)]
        models: Vec<String>,
    },
    /// The commands and skills a harness offers, answering
    /// [`crate::ClientRequest::ListHarnessCommands`], commands first and then
    /// skills, each in the harness's own order.
    HarnessCommands {
        /// Every entry, without duplicates by invocation.
        commands: Vec<crate::HarnessCommand>,
        /// Whether this harness takes `/goal` here, and how (ADR-144).
        /// `None` from a daemon without goals or for a harness without them,
        /// so a client hides `/goal`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        goals: Option<crate::GoalSupport>,
    },
    /// Answer to [`crate::ClientRequest::ThreadGoal`] (ADR-144).
    ThreadGoal {
        /// The thread's goal after the command; `None` when it has none.
        #[serde(default)]
        goal: Option<crate::ThreadGoal>,
    },
    /// Answer to `SetComputerName` (ADR-141): the name the computer goes by
    /// now.
    ComputerName {
        /// The name every device shows: the one a person gave it, or else its
        /// host name.
        name: String,
        /// Whether a person named it; `false` when `name` is the host name.
        custom: bool,
    },
    /// A request with no payload completed successfully.
    Ack,
    /// One thread's dev servers, answering `LocalServers` `watch` (ADR-158).
    LocalServers {
        /// The list as this connection sees it.
        view: crate::local_servers::LocalServersView,
    },
    /// A tunnel is connected to its server, answering `LocalServers`
    /// `open_tunnel` (ADR-158). Bytes travel as `tunnel_data` binary frames
    /// on `stream_id`.
    TunnelOpened {
        /// The binary stream id for this tunnel, unique on the connection.
        stream_id: u32,
    },
    /// The devices (ADR-153).
    Devices {
        /// The list as this connection sees it.
        view: crate::devices::DevicesView,
    },
    /// The Labs → Devices switches (ADR-153), answering `Devices`
    /// `settings` and `set_settings`.
    DevicesSettings {
        /// The switches as this connection sees them.
        settings: crate::devices::DevicesSettingsView,
    },
    /// A device's screen is being watched, answering `Devices` `watch`
    /// (ADR-153). Stills arrive as `device_frame` binary frames on
    /// `stream_id`.
    DeviceWatch {
        /// The binary stream id for this watch, unique on the connection.
        stream_id: u32,
    },
    /// The preview tunnel setting (ADR-158).
    PreviewTunnelSettings {
        /// The setting.
        settings: crate::local_servers::PreviewTunnelSettings,
        /// Whether this connection may change it.
        #[serde(default = "editable_by_default")]
        editable: bool,
    },
    /// The computer's own browser (ADR-283), answering `ServerBrowser`.
    ServerBrowser {
        /// The browser as this connection sees it.
        view: crate::server_browser::ServerBrowserView,
    },
    /// The tab a `ServerBrowser` `open` opened.
    ServerBrowserTab {
        /// The tab, whose page may still be loading.
        tab: crate::server_browser::ServerBrowserTab,
    },
    /// A tab is being watched, answering `ServerBrowser` `watch`. Stills
    /// arrive as `browser_frame` binary frames on `stream_id`.
    ServerBrowserWatch {
        /// The binary stream id for this watch, unique on the connection.
        stream_id: u32,
    },
    /// The agent browser setting (ADR-148).
    BrowserSettings {
        /// The setting.
        settings: crate::browser::BrowserAgentSettings,
        /// Whether this connection may change it.
        #[serde(default = "editable_by_default")]
        editable: bool,
    },
}

/// A protocol-level failure.
///
/// `hint` is written for the user and says what to do next; the UI may render
/// it verbatim under the error. Never put a secret in `message` or `hint`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProtoError {
    /// Stable machine-readable error class.
    pub code: ProtoErrorCode,
    /// What happened.
    pub message: String,
    /// What to do about it.
    pub hint: Option<String>,
}

impl ProtoError {
    /// Builds an error with a user-facing hint.
    pub fn new(code: ProtoErrorCode, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    /// Builds an error without a hint.
    pub fn plain(code: ProtoErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// The standard response for a request whose phase has not landed.
    pub fn unsupported(feature: &str, phase: &str) -> Self {
        Self::new(
            ProtoErrorCode::Unsupported,
            format!("{feature} is not implemented yet"),
            format!("Upgrade the daemon when {phase} ships, or use the CLI"),
        )
    }

    /// The standard response for a request this daemon build does not implement.
    pub fn not_implemented(feature: &str) -> Self {
        Self::new(
            ProtoErrorCode::NotImplemented,
            format!("{feature} is not implemented in this daemon"),
            format!("Upgrade the daemon when {feature} ships; no state was changed"),
        )
    }
}

/// Machine-readable protocol error classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProtoErrorCode {
    /// The frame did not match the contract.
    InvalidRequest,
    /// The device is not paired or its token expired.
    Unauthorized,
    /// The device is paired but lacks the required scope.
    Forbidden,
    /// The thread, host or resource does not exist.
    NotFound,
    /// The request conflicts with current state.
    Conflict,
    /// The feature has not shipped in this daemon at all.
    Unsupported,
    /// The feature is part of the contract but not implemented by this build.
    ///
    /// Unlike [`Self::Unsupported`], this names a known phase gap rather than
    /// an unknown protocol version or capability.
    NotImplemented,
    /// The daemon or an upstream is rate limited.
    RateLimited,
    /// A write may have reached its destination before the connection failed.
    ///
    /// The daemon cannot tell whether a prompt or steer landed, so the client
    /// must not resend it: the text may already be in the turn.
    DeliveryUnclear,
    /// A new thread asked to start from the remote's default branch, but the
    /// repository has no usable remote or it could not be reached.
    ///
    /// Nothing was created. The client can retry, or start from the local
    /// branch instead.
    OriginUnavailable,
    /// Saved pull request watches could not be loaded. Retry the change.
    PrWatchesUnavailable,
    /// An internal failure; retryable at the client's discretion.
    Internal,
}

/// One ordered event.
///
/// Events are appends to a thread's log. The UI applies them in `seq` order;
/// unknown variants must be ignored so a newer daemon can talk to an older
/// client without a protocol break (ADR-003).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "`ThreadUpserted` is the most common event, so boxing it would add an allocation \
              to nearly every event; its rarely-set parts are already boxed"
)]
pub enum Event {
    /// The thread projection changed; upsert the row.
    ThreadUpserted(ThreadSummary),
    /// The thread moved to another harness between turns.
    ///
    /// The transcript shows this as a quiet divider so the person can see
    /// where one provider stopped and the next began.
    HarnessSwitched {
        /// Thread.
        thread_id: ThreadId,
        /// Harness the thread ran on until now.
        from: crate::HarnessKind,
        /// Harness the next turn runs on.
        to: crate::HarnessKind,
    },
    /// The thread moved to another project between turns (ADR-112).
    ///
    /// The transcript shows a quiet divider: files stayed in `from`, and the
    /// next turn runs in `to`.
    ThreadMoved {
        /// Thread.
        thread_id: ThreadId,
        /// Folder the thread ran in until now.
        from: String,
        /// Folder the next turn runs in.
        to: String,
    },
    /// A turn started.
    TurnStarted {
        /// Thread.
        thread_id: ThreadId,
        /// Turn.
        turn_id: TurnId,
        /// Start time.
        started_at: DateTime<Utc>,
        /// Harness this turn ran on, when the daemon knows it.
        ///
        /// A thread can change harness between turns, so a turn names the
        /// provider that produced it instead of borrowing the thread's current
        /// one. Older journals omit it; the client then falls back to the
        /// summary's harness.
        #[serde(default)]
        #[ts(optional)]
        harness: Option<crate::HarnessKind>,
    },
    /// Streaming text from the agent.
    MessageDelta {
        /// Thread.
        thread_id: ThreadId,
        /// Turn.
        turn_id: TurnId,
        /// Stable item id for the message being streamed.
        item_id: String,
        /// Text chunk.
        text: String,
    },
    /// A stream item finished and can be committed to the transcript.
    ItemCompleted {
        /// Thread.
        thread_id: ThreadId,
        /// Turn the item belongs to.
        turn_id: TurnId,
        /// The completed item.
        item: Item,
        /// When the item was authored in the conversation it came from.
        ///
        /// Imported transcripts carry their own timestamps, so a restored
        /// thread shows when each message was really written. Absent means the
        /// item has no source time and the journal's own time applies.
        #[serde(default)]
        #[ts(optional)]
        at: Option<DateTime<Utc>>,
    },
    /// A tool call changed state.
    ToolCall {
        /// Thread.
        thread_id: ThreadId,
        /// Turn.
        turn_id: TurnId,
        /// Current tool-call state.
        tool_call: ToolCall,
    },
    /// The agent published a plan, replacing any earlier one.
    Plan {
        /// Thread.
        thread_id: ThreadId,
        /// Turn the plan belongs to.
        turn_id: TurnId,
        /// Every step, in the agent's order.
        entries: Vec<crate::PlanStep>,
    },
    /// The harness is waiting for a decision.
    ApprovalRequested {
        /// Thread.
        thread_id: ThreadId,
        /// Turn.
        turn_id: TurnId,
        /// Opaque approval id.
        approval_id: String,
        /// Subagent that raised the hand, when it belongs to one.
        ///
        /// The approval is emitted on the parent thread with a namespaced
        /// approval id; this names the child so the UI can attribute it.
        #[serde(default)]
        subagent_id: Option<SubagentId>,
        /// The harness's own subagent that raised the hand, when one did
        /// (ADR-155): its [`crate::NativeSubagent::task_id`] on this thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        native_subagent: Option<String>,
        /// What kind of hand is raised.
        kind: ApprovalKind,
        /// What the harness wants to do.
        prompt: String,
        /// Selectable answers, when the hand is a question.
        options: Vec<ApprovalOption>,
        /// The questions themselves, when the agent asked structured ones
        /// (ADR-156). Empty for every other hand.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(as = "Option<Vec<crate::ApprovalQuestion>>", optional)]
        questions: Vec<crate::ApprovalQuestion>,
    },
    /// An approval or question was answered.
    ///
    /// The daemon emits this after the harness accepted the answer, so every
    /// client can resolve the cue from the stream instead of trusting the
    /// device that pressed Go/Hold.
    ApprovalResolved {
        /// Thread.
        thread_id: ThreadId,
        /// Approval that was answered.
        approval_id: String,
        /// Selected option id, when the hand was a question.
        option_id: Option<String>,
        /// The answering daemon separated private questions before accepting this answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        public_answer: Option<bool>,
        /// Device that answered, when the daemon knows it.
        by_device: Option<DeviceId>,
    },
    /// A guest submitted a message that waits for the owner (ADR-044).
    ///
    /// The message has not run: it appears at the end of the thread as a
    /// request, and the owner sends or dismisses it.
    GuestRequested {
        /// Thread.
        thread_id: ThreadId,
        /// The waiting message, including its file names and sizes.
        request: crate::guest::GuestRequest,
    },
    /// A waiting guest message was sent (and ran) or dismissed.
    GuestRequestResolved {
        /// Thread.
        thread_id: ThreadId,
        /// Request that was answered.
        request_id: String,
        /// True when the owner sent it, false when they dismissed it.
        sent: bool,
    },
    /// A turn finished.
    TurnCompleted {
        /// Thread.
        thread_id: ThreadId,
        /// Turn.
        turn_id: TurnId,
        /// Usage for this turn.
        usage: Usage,
        /// How it finished.
        status: TurnStatus,
        /// Files this turn changed, when the daemon recorded snapshots.
        ///
        /// The stream renders its change-set card from this; older journals
        /// simply omit it and the card falls back to the Changes panel.
        #[serde(default)]
        #[ts(optional)]
        changes: Option<crate::fs::FsTurnChanges>,
        /// The thread's goal goes on after this turn (ADR-144): rein started
        /// the next turn toward it in the same step, so the work is not
        /// finished and nothing should say it is. An older daemon omits it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        goal_continues: bool,
    },
    /// An earlier prompt was edited: the named message and everything after it
    /// are no longer part of the thread.
    ///
    /// A client folds this by dropping the user message's cue turn and every
    /// later turn. The prompt itself comes back only to the device that asked,
    /// in the `Rewound` answer, so a replay never reopens a composer.
    ThreadRewound {
        /// Thread.
        thread_id: ThreadId,
        /// The user message the active thread now ends before.
        before_item_id: String,
        /// Whether workspace files were put back to the pre-message snapshot.
        #[serde(default)]
        files_restored: bool,
        /// The durable restore record that committed with this cut, when files
        /// were restored. A restarted daemon uses it to finish or roll back a
        /// restore that was interrupted before the commit.
        #[serde(default)]
        #[ts(optional)]
        restore_id: Option<String>,
        /// When the rewind happened.
        at: DateTime<Utc>,
    },
    /// A rewind's native provider boundary was refused, so the next session
    /// continues from a bounded handoff instead.
    ///
    /// The dialog plans the method from what the provider recorded; the
    /// provider can still refuse the named boundary when the next session
    /// starts. This event is journaled at that moment so the person is told,
    /// and every connected client can say the same thing.
    RewindFellBack {
        /// Thread whose pending native rewind became a handoff.
        thread_id: ThreadId,
        /// When the fallback happened.
        at: DateTime<Utc>,
    },
    /// The agent state changed; drives the orb or static glyph.
    AgentStateChanged {
        /// Thread.
        thread_id: ThreadId,
        /// New state.
        state: AgentState,
    },
    /// A usage limit was hit.
    UsageLimitHit {
        /// Thread.
        thread_id: ThreadId,
        /// When the provider resets, if known.
        reset_at: Option<DateTime<Utc>>,
        /// Whether the daemon has armed auto-resume.
        auto_resume: bool,
    },
    /// A harness diagnostic shown in the transcript without raising a failure
    /// or requesting attention.
    SystemNotice {
        /// Thread whose session reported the notice.
        thread_id: ThreadId,
        /// What the harness reported.
        message: String,
    },
    /// A daemon or harness error that the user should see.
    Error {
        /// Thread, when the error belongs to one.
        thread_id: Option<ThreadId>,
        /// What happened.
        message: String,
        /// What to do.
        hint: Option<String>,
        /// Whether a retry is safe.
        retryable: bool,
    },
    /// A watched path changed on disk.
    ///
    /// Filesystem events are **transient**: they are not written to the journal
    /// and carry the current durable sequence number instead of a new one, so a
    /// client must deliver them without advancing its resume cursor.
    FsChanged {
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative path that changed.
        path: String,
        /// What happened.
        change: crate::fs::FsChangeKind,
        /// When the daemon observed it.
        at: DateTime<Utc>,
    },
    /// Watched paths that changed on disk, gathered over about 100 ms, one
    /// entry per path (ADR-209). Sent instead of [`Event::FsChanged`] to a
    /// watch that asked for `batch`.
    ///
    /// Transient like [`Event::FsChanged`].
    FsChangedBatch {
        /// Canonical workspace root.
        workspace: String,
        /// The changed paths, each with its last change.
        changes: Vec<crate::fs::FsChange>,
        /// Some changes were lost (the daemon fell behind a burst): the
        /// client re-reads what it shows from this workspace.
        #[serde(default)]
        rescan: bool,
        /// When the daemon sent the batch.
        at: DateTime<Utc>,
    },
    /// One streamed batch of workspace search results.
    ///
    /// Like [`Event::FsChanged`], this is transient and never journaled.
    FsSearchBatch {
        /// Correlation id from `FsSearchStarted`.
        search_id: String,
        /// Matches in this batch.
        results: Vec<crate::fs::FsSearchMatch>,
        /// True on the last batch.
        done: bool,
        /// True when the daemon hit its result cap.
        truncated: bool,
    },
    /// A watched pull request's checks changed.
    ///
    /// Produced by the daemon's backoff poller rather than by the forge's own
    /// webhooks, so it is transient: it carries the current durable sequence
    /// number and is never journaled. Clients refresh the checks tab when they
    /// see it.
    ForgeChecksUpdated {
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// New snapshot, including the aggregate state.
        checks: crate::forge::ForgeChecks,
    },
    /// The daemon's host list changed: a host was switched on or off for the
    /// account (ADR-057).
    ///
    /// Transient like [`Event::FsChanged`]. It carries the whole list, as
    /// [`crate::ClientRequest::ListHosts`] would answer it, so a client
    /// replaces its hosts rather than patching them. A client that missed it
    /// gets the same list from the next `hello` or `ListHosts`.
    HostsChanged {
        /// Every host this daemon offers, as `ListHosts` returns them.
        hosts: Vec<HostSummary>,
        /// The computer's name, as `hello` reports it (ADR-141). Sent also
        /// when only the name changed. Absent from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<String>", optional)]
        computer_name: Option<String>,
    },
    /// The skill registry or one installed copy changed.
    ///
    /// Transient like [`Event::FsChanged`]: a client re-lists instead of
    /// trying to replay skill state from the journal.
    SkillsChanged {
        /// Host whose skills changed.
        host: crate::HostId,
        /// When the daemon observed it.
        at: DateTime<Utc>,
    },
    /// A folder the skill switch set aside could not go back when the skill
    /// was turned on, because another folder now sits where it was. It is
    /// listed under Moved aside (ADR-130). Transient: clients show a notice.
    SkillFolderKept {
        /// Host whose folder it is.
        host: crate::HostId,
        /// The skill's name.
        name: String,
        /// Where it could not go back to.
        path: String,
    },
    /// The result of a background skill sync.
    ///
    /// Transient; the durable state is the registry itself. Clients render the
    /// status bar from this event and fall back to `SkillsList` on reconnect.
    SyncStatus(crate::skills::SkillSyncStatus),
    /// The client's multipath transport changed state (ADR-009).
    ///
    /// The daemon never emits this: the client owns path selection and
    /// synthesises the event locally so the status bar can show which path is
    /// carrying the session, its RTT, and that the session is encrypted. Like
    /// [`Event::FsChanged`], it is transient and carries no durable sequence.
    TransportStatus(crate::transport::TransportStatus),
    /// Workflow definitions, runs or questions changed (ADR-152).
    ///
    /// Transient, on [`crate::Topic::Workflows`]: a client that reconnects
    /// re-reads with `WorkflowRequest::List`, `Runs` and `Asks`.
    WorkflowChanged {
        /// What happened.
        reason: crate::workflows::WorkflowChangeReason,
        /// The workflow involved, when one is.
        workflow: Option<String>,
        /// The run involved, when one is.
        run_id: Option<crate::workflows::WorkflowRunId>,
        /// The question a run just opened, for a notification.
        ask: Option<crate::workflows::WorkflowAsk>,
    },
    /// Memories changed or were handed to a turn (ADR-085).
    ///
    /// Transient, on [`crate::Topic::Memory`]: a client that reconnects reads
    /// the current state with `MemoryRequest::List` or `MemoryRequest::Thread`.
    MemoryChanged {
        /// The memories that changed; empty when settings changed.
        ids: Vec<crate::memory::MemoryId>,
        /// What happened.
        reason: crate::memory::MemoryChangeReason,
        /// The thread involved: the one a memory was injected into, or whose
        /// agent wrote it.
        thread_id: Option<ThreadId>,
    },
    /// One MCP server changed runtime status (ADR-006).
    ///
    /// This is a **transient** event: the hub can start, fail and restart a
    /// server without a client turn, so it must not consume a durable
    /// sequence. A client reconnecting learns the current state from
    /// [`crate::ClientRequest::McpList`].
    McpServerStatus {
        /// Server name.
        server: String,
        /// New status.
        status: crate::mcp::McpServerStatusKind,
        /// Cached tool count.
        tool_count: u32,
        /// Redacted failure or restart reason.
        message: Option<String>,
        /// Where the server's sign-in stands, as in
        /// [`crate::mcp::McpServerView::sign_in`] (ADR-265).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        sign_in: Option<crate::mcp::McpSignInState>,
        /// When the hub observed it.
        at: DateTime<Utc>,
    },
    /// One MCP tool call passed through the hub, for the live audit view.
    ///
    /// Transient for the same reason as [`Event::McpServerStatus`]. The
    /// daemon's durable `RemoteAudit` trail records the authoritative entry.
    McpToolCalled {
        /// Server namespace.
        server: String,
        /// Unqualified tool name.
        tool: String,
        /// Fully qualified name the model used.
        qualified_name: String,
        /// Who invoked it.
        caller: crate::mcp::McpCaller,
        /// Whether the call succeeded.
        ok: bool,
        /// Round trip in milliseconds.
        duration_ms: u64,
        /// Redacted failure message.
        error: Option<String>,
        /// When the call returned.
        at: DateTime<Utc>,
    },
    /// A shared MCP tool call is waiting for the owner's decision (ADR-037).
    ///
    /// Transient: the pending set is re-read with
    /// [`crate::mcp::McpRequest::PendingApprovals`] after a reconnect. The call
    /// fails closed when the approval expires or is cancelled.
    McpShareApprovalRequested {
        /// What the owner is asked to approve.
        approval: crate::mcp::McpShareApproval,
    },
    /// MCP sync between the account's machines moved on (ADR-136): a sync
    /// finished, a server arrived or is waiting for its secrets, or a
    /// conflict was found or settled. Transient: a reconnecting client asks
    /// [`crate::mcp::McpRequest::SyncStatus`] and lists the servers again.
    McpSyncChanged {
        /// The status now.
        status: crate::mcp_sync::McpSyncStatus,
    },
    /// One server's MCP Apps were turned on or off on this computer
    /// (ADR-149). Transient: open apps of that server on this computer stop
    /// at once; a reconnecting client learns the switch from the app request
    /// it makes next.
    McpAppsChanged {
        /// Server name, as it is now.
        server: String,
        /// The server's identity, as [`crate::McpAppRef::server_id`] records
        /// it. A rename keeps it, so an open app finds its server by this
        /// rather than by the name it was shown under. Absent from an older
        /// daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        server_id: Option<String>,
        /// Whether its apps render now.
        enabled: bool,
    },
    /// A pending shared MCP tool call was answered or expired.
    ///
    /// Transient for the same reason as
    /// [`Event::McpShareApprovalRequested`].
    McpShareApprovalResolved {
        /// Approval that is no longer pending.
        approval_id: String,
        /// What happened to it.
        decision: crate::ApprovalDecision,
    },
    /// A parent thread spawned a subagent (ADR-039).
    ///
    /// Durable: appended to the **parent's** log so a reconnecting client can
    /// rebuild the delegation tree even if the spawn response was lost.
    SubagentSpawned {
        /// Thread that delegated the work.
        parent_thread_id: ThreadId,
        /// The new child.
        subagent: SubagentView,
    },
    /// A subagent changed state or progress.
    ///
    /// Transient like [`Event::McpServerStatus`]: budget counters and orb state
    /// change without a client turn, so this carries the current durable
    /// sequence instead of consuming one.
    SubagentUpdated {
        /// Thread that delegated the work.
        parent_thread_id: ThreadId,
        /// Current view.
        subagent: SubagentView,
    },
    /// A subagent reached a terminal state.
    ///
    /// Durable, like [`Event::SubagentSpawned`], and written to the parent's
    /// log with the child thread id in the view.
    SubagentFinished {
        /// Thread that delegated the work.
        parent_thread_id: ThreadId,
        /// Final view, including the result.
        subagent: SubagentView,
    },
    /// A subagent the thread's harness runs by itself started or changed
    /// (ADR-155).
    ///
    /// Durable: written to the thread's log, so the Subagents tab lists past
    /// subagents after a reload. Each carries the whole current view, which
    /// replaces the one with the same `task_id`.
    NativeSubagentUpdated {
        /// Thread whose harness runs it.
        thread_id: ThreadId,
        /// Turn it started in.
        turn_id: TurnId,
        /// Current view.
        subagent: crate::NativeSubagent,
    },
    /// The thread's conversation started compacting, or a compaction rein
    /// had not seen start was found over (ADR-245).
    ///
    /// Durable: written to the thread's log, so the work-log row and
    /// `rein__checkpoint_get` survive a restart. A record from a fork's first
    /// compaction names its parent's latest in `supersedes`.
    CompactionRecorded {
        /// Thread.
        thread_id: ThreadId,
        /// Turn it ran in, when it ran in one (the row's place). Left out,
        /// never `null`, when it ran in none, as the binding says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        turn_id: Option<TurnId>,
        /// The whole record.
        record: Box<crate::CompactionRecord>,
    },
    /// A compaction changed: it finished, failed or stopped, its summary
    /// arrived, or its checkpoint was built (ADR-245). Replaces the record
    /// with the same id.
    CompactionUpdated {
        /// Thread.
        thread_id: ThreadId,
        /// Turn it ran in, when it ran in one. Left out, never `null`, when
        /// it ran in none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        turn_id: Option<TurnId>,
        /// The whole record.
        record: Box<crate::CompactionRecord>,
    },
    /// An agent asked for a secret in a private card (ADR-151).
    ///
    /// The card holds what the agent wrote, never a value. A card whose turn
    /// ended without [`Event::SecretRequestResolved`] is no longer waiting.
    SecretRequested {
        /// Thread.
        thread_id: ThreadId,
        /// Turn that asked.
        turn_id: TurnId,
        /// The card.
        request: crate::SecretRequest,
    },
    /// A secret card was answered, declined, cancelled or timed out.
    SecretRequestResolved {
        /// Thread.
        thread_id: ThreadId,
        /// The card's id.
        request_id: String,
        /// How it ended; never [`crate::SecretRequestStatus::Pending`].
        status: crate::SecretRequestStatus,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TerminalExit;

    #[test]
    fn issue_pages_accept_older_replies_and_keep_the_source_when_present() {
        use serde_json::json;
        for (tracker, from) in [
            ("linear_issues", json!({"account_id":"a", "team_id":"t"})),
            (
                "jira_issues",
                json!({"account_id":"a", "jira_project_id":"p"}),
            ),
        ] {
            let mut page =
                json!({"type": tracker, "issues": [], "next_cursor": null, "read_only": false});
            for source in [None, Some(from)] {
                if let Some(source) = source {
                    page["from"] = source;
                }
                let decoded: ResponseBody = serde_json::from_value(page.clone()).unwrap();
                assert_eq!(serde_json::to_value(decoded).unwrap(), page);
            }
        }
    }

    #[test]
    fn event_serialises_with_internal_type_and_stable_names() {
        let event = Event::AgentStateChanged {
            thread_id: ThreadId::new("th_1"),
            state: AgentState::AwaitingApproval,
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "agent_state_changed");
        assert_eq!(value["state"], "awaiting_approval");
        assert_eq!(value["thread_id"], "th_1");
    }

    #[test]
    fn server_frame_tags_are_stable() {
        let frame = ServerFrame::Event {
            seq: 4,
            event: Event::UsageLimitHit {
                thread_id: ThreadId::new("th_1"),
                reset_at: None,
                auto_resume: true,
            },
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert!(json.contains("\"kind\":\"event\""));
        assert!(json.contains("\"type\":\"usage_limit_hit\""));
    }

    #[test]
    fn terminal_frames_have_stable_tags() {
        let frame = ServerFrame::TerminalEvent {
            event: TerminalExitNotice {
                terminal_id: crate::TerminalId::new("term_1"),
                thread_id: None,
                exit: TerminalExit {
                    status: 0,
                    signal: None,
                    at: Utc::now(),
                },
            },
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert!(json.contains("\"kind\":\"terminal_event\""), "{json}");
        assert!(json.contains("\"terminal_id\":\"term_1\""), "{json}");

        let response = ResponseBody::TerminalAttached {
            terminal: TerminalInfo {
                terminal_id: crate::TerminalId::new("term_1"),
                stream_id: 1,
                thread_id: None,
                host: crate::HostId::new("host_atlas"),
                cwd: "/tmp".into(),
                shell: "/bin/sh".into(),
                cols: 80,
                rows: 24,
                alive: true,
                viewers: 1,
                exit: None,
            },
            snapshot: "hello".into(),
            start_seq: 3,
            snapshot_follows: true,
        };
        let value = serde_json::to_value(ServerFrame::Response {
            id: 1,
            result: Ok(response),
        })
        .unwrap();
        assert_eq!(value["result"]["Ok"]["type"], "terminal_attached");
        assert_eq!(value["result"]["Ok"]["start_seq"], 3);
        let mut body = value["result"]["Ok"].clone();
        assert_eq!(body["snapshot_follows"], true);
        body.as_object_mut().unwrap().remove("snapshot_follows");
        assert!(matches!(
            serde_json::from_value::<ResponseBody>(body).unwrap(),
            ResponseBody::TerminalAttached {
                snapshot_follows: false,
                ..
            }
        ));
    }

    #[test]
    fn hello_carries_the_daemons_machine_and_tolerates_an_older_daemon() {
        let value = serde_json::json!({
            "type": "hello",
            "protocol_version": 1,
            "server_version": "1.0.1",
            "device_id": "dev_1",
            "daemon_machine_id": "m_atlas",
            "local_host": "host_atlas",
            "hosts": [],
            "daemon_timezone": "Europe/Berlin",
        });
        match serde_json::from_value::<ResponseBody>(value.clone()).unwrap() {
            ResponseBody::Hello {
                daemon_machine_id,
                daemon_timezone,
                ..
            } => {
                assert_eq!(daemon_machine_id.as_deref(), Some("m_atlas"));
                assert_eq!(daemon_timezone, "Europe/Berlin");
            }
            other => panic!("unexpected body: {other:?}"),
        }

        // A daemon older than these fields answers without them. Their absence
        // must not fail the handshake; the client falls back to the local host
        // name and its own zone.
        let mut older = value;
        older.as_object_mut().unwrap().remove("daemon_machine_id");
        older.as_object_mut().unwrap().remove("daemon_timezone");
        match serde_json::from_value::<ResponseBody>(older).unwrap() {
            ResponseBody::Hello {
                daemon_machine_id,
                daemon_timezone,
                thread_lifecycle,
                account_limits,
                usage_hidden_models,
                memory,
                workflows,
                usage_model_merges,
                client_message_ids,
                self_update,
                connect_sign_in,
                thread_search,
                always_on,
                project_config,
                machine_appearance,
                appearance,
                home_widgets,
                project_folders,
                voice_words,
                guarded_delete,
                guarded_revert,
                fs_search_cancel,
                fs_find_files,
                fs_download,
                journal_space,
                schedule_filters,
                schedule_revision,
                project_override_fields,
                daemon_now,
                mcp_edits,
                pinned_writes,
                staged_selections,
                idempotent_actions,
                pr_actions,
                subagent_launch,
                ..
            } => {
                // ... and ignores what a spawn says about the child's limits.
                assert!(!subagent_launch);
                assert!(!pr_actions);
                // ... and cannot parse the MCP editor's create or update.
                assert!(!mcp_edits);
                assert_eq!(pinned_writes, None);
                assert_eq!(staged_selections, None);
                // ... and would refuse a repeated approval answer and stop
                // whatever runs now on a repeated Stop (ADR-210).
                assert!(!idempotent_actions);
                assert_eq!(daemon_machine_id, None);
                // ... and says nothing of its clock: the client compares on its own.
                assert_eq!(daemon_now, None);
                // ... and cannot parse `FsSearchCancel` (ADR-209).
                assert!(!fs_search_cancel);
                // ... or `FsFindFiles` and `FsDownload` (ADR-256).
                assert!(!fs_find_files);
                assert!(!fs_download);
                // ... or `GetJournalSpace` (ADR-263).
                assert!(!journal_space);
                // ... and drops a webhook task's filters (ADR-268).
                assert!(!schedule_filters);
                assert!(!schedule_revision);
                assert!(!project_override_fields);
                // ... and ignores a delete's `base_etag` (ADR-222).
                assert!(!guarded_delete);
                assert!(!guarded_revert);
                // ... and reads no rein.json (ADR-147).
                assert!(!project_config);
                // ... and keeps no home-screen widgets (ADR-276).
                assert!(!home_widgets);
                // ... and keeps one folder per project (ADR-278).
                assert!(!project_folders);
                // ... and keeps no spellings for dictation (ADR-282).
                assert!(!voice_words);
                // ... and keeps no computer colour (ADR-150).
                assert!(!machine_appearance);
                assert_eq!(appearance, crate::MachineAppearance::default());
                // ... and keeps no uptime record: whether it is usually on is unknown.
                assert_eq!(always_on, None);
                // ... and cannot search message text (ADR-110).
                assert!(!thread_search);
                // ... and cannot sign this computer in for the desktop.
                assert!(!connect_sign_in);
                // ... and cannot be updated from another rein.
                assert_eq!(self_update, None);
                assert_eq!(daemon_timezone, "");
                // An older daemon speaks ADR-004's three tabs.
                assert_eq!(thread_lifecycle, 1);
                // ... and reads no account limits.
                assert!(!account_limits);
                // ... and keeps no hidden models.
                assert!(!usage_hidden_models);
                // ... and has no memory store.
                assert!(!memory);
                // ... and runs no workflows (ADR-152).
                assert!(!workflows);
                // ... and merges no models.
                assert!(!usage_model_merges);
                // ... and would append a resent message twice.
                assert!(!client_message_ids);
            }
            other => panic!("unexpected body: {other:?}"),
        }
    }

    #[test]
    fn hello_carries_the_daemons_clock() {
        let value = serde_json::json!({
            "type": "hello",
            "protocol_version": 1,
            "server_version": "2.8.0",
            "device_id": "dev_1",
            "local_host": "host_atlas",
            "hosts": [],
            "daemon_now": "2026-12-19T10:00:00.250Z",
        });
        let parsed = serde_json::from_value::<ResponseBody>(value).unwrap();
        let ResponseBody::Hello { daemon_now, .. } = &parsed else {
            panic!("unexpected body: {parsed:?}");
        };
        let expected = "2026-12-19T10:00:00.250Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(*daemon_now, Some(expected));
        // Written back as one RFC 3339 string a browser's `Date.parse` reads.
        let written = serde_json::to_value(&parsed).unwrap();
        let stamp = written["daemon_now"].as_str().unwrap();
        assert_eq!(stamp.parse::<DateTime<Utc>>().unwrap(), expected);
    }

    #[test]
    fn subscribe_answers_and_journal_ids_stay_compatible_both_ways() {
        // An older daemon's answer has neither field: the client replays.
        let older = serde_json::json!({"type": "subscribed", "replay_through": 7});
        assert_eq!(
            serde_json::from_value::<ResponseBody>(older.clone()).unwrap(),
            ResponseBody::Subscribed {
                replay_through: 7,
                snapshot_required: false,
            }
        );
        // A replayed answer is written exactly as an older daemon wrote it.
        let replayed = ResponseBody::Subscribed {
            replay_through: 7,
            snapshot_required: false,
        };
        assert_eq!(serde_json::to_value(&replayed).unwrap(), older);
        let skipped = ResponseBody::Subscribed {
            replay_through: 9,
            snapshot_required: true,
        };
        assert_eq!(
            serde_json::to_value(&skipped).unwrap()["snapshot_required"],
            serde_json::json!(true)
        );

        let hello = serde_json::json!({
            "type": "hello",
            "protocol_version": 1,
            "server_version": "2.2.0",
            "device_id": "dev_1",
            "local_host": "host_atlas",
            "hosts": [],
            "journal_id": "jrn_1",
        });
        match serde_json::from_value::<ResponseBody>(hello).unwrap() {
            ResponseBody::Hello { journal_id, .. } => {
                assert_eq!(journal_id.as_deref(), Some("jrn_1"));
            }
            other => panic!("unexpected body: {other:?}"),
        }
    }

    #[test]
    fn response_errors_keep_the_hint() {
        let error = ProtoError::new(
            ProtoErrorCode::Unsupported,
            "terminal is not implemented yet",
            "Upgrade the daemon when phase 2 ships",
        );
        assert_eq!(error.code, ProtoErrorCode::Unsupported);
        assert!(error.hint.unwrap().contains("phase 2"));
    }
}
