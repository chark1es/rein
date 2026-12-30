//! The rein wire contract.
//!
//! `rein-protocol` owns every type that crosses the WebSocket between a client
//! (desktop, mobile or web) and the daemon. JSON frames carry commands, events
//! and control messages; binary frames carry PTY output and blob chunks
//! (ADR-001, ADR-002, ADR-007).
//!
//! TypeScript bindings are generated from these types by `ts-rs` and checked
//! into `apps/ui/src/gen`. The `export_typescript_bindings` test is the single
//! writer of that directory; `scripts/check-bindings.sh` fails when it drifts.
//!
//! Conventions:
//! - JSON enums are internally tagged (`type` or `kind`) with snake_case
//!   discriminants so the generated TypeScript is a stable union.
//! - Timestamps are RFC 3339 strings (`chrono::DateTime<Utc>`).
//! - 64-bit counters are serialised as JSON numbers and typed as `number` in
//!   TypeScript. Every value rein counts (tokens, cost, sequence) is far below
//!   `Number.MAX_SAFE_INTEGER`.
//!
//! # Resume sequence (ADR-003)
//!
//! [`ServerFrame::Event::seq`] is a durable, daemon-global, monotonically
//! increasing sequence number shared by every thread. It is allocated by the
//! SQLite journal and survives a daemon restart. Clients persist the last value
//! they applied and send it back as [`ClientRequest::Subscribe::since_seq`]
//! (global replay) or [`ClientRequest::GetThread::since_seq`] (one thread), so a
//! reconnect can never skip an event.

#![deny(missing_docs)]

mod acp_agent;
pub mod app_appearance;
mod appearance;
mod binary;
mod blob;
mod branch_naming;
pub mod browser;
mod client;
mod common;
pub mod compaction;
pub mod computer_name;
pub mod connect;
pub mod device_providers;
pub mod devices;
pub mod forge;
mod fs;
mod git_actions;
mod goals;
mod guest;
mod harness;
mod harness_setup;
pub mod home_widgets;
mod host_load;
mod host_update;
mod ids;
pub mod import;
pub mod instructions;
pub mod issues;
pub mod jira;
mod journal_space;
pub mod legacy;
pub mod library_sync;
pub mod local_servers;
pub mod local_speech;
mod managed_policy;
pub mod mcp;
pub mod mcp_sync;
pub mod memory;
pub mod memory_identity;
pub mod memory_text;
mod notifications;
pub mod project_config;
pub mod project_folders;
pub mod projects;
pub mod provider_catalog;
mod proxy;
pub mod pull_request_actions;
pub mod pull_request_artifacts;
pub mod pull_request_review;
pub mod pull_request_stacks;
mod relay_status;
mod rewind;
mod schedules;
mod secrets;
mod server;
pub mod server_browser;
pub mod skills;
mod subagents;
mod terminal;
mod text_generation;
mod transport;
/// The `TS` derive: `ts_rs`'s with the `ts` feature, otherwise one that
/// generates nothing (see rein-ts-noop).
mod ts {
    #[cfg(not(feature = "ts"))]
    pub use rein_ts_noop::TS;
    #[cfg(feature = "ts")]
    pub use ts_rs::TS;

    // Cargo cannot make a dependency depend on a feature being off, and it
    // warns about one that nothing uses.
    #[cfg(feature = "ts")]
    use rein_ts_noop as _;

    // Says in every plain test run that the bindings were not checked.
    #[cfg(all(test, not(feature = "ts")))]
    #[test]
    #[ignore = "needs the `ts` feature: run scripts/check-bindings.sh"]
    fn the_typescript_bindings_are_current() {}
}
pub mod relay_restart;
mod usage;
pub mod vault_status;
pub mod vault_sync;
pub mod voice_words;
pub mod workflows;
mod worktrees;

pub use acp_agent::{
    AcpAgent, AcpAgentMode, AcpAgentModel, AcpAgentProbe, AcpAgentSpec, AcpWorkingDir,
};
pub use app_appearance::{
    APP_APPEARANCE_VERSION, AppAppearanceChange, AppAppearanceOp, AppAppearanceRequest,
    AppAppearanceResult, AppAppearanceView, AppColorScheme, AppCustomTheme, AppSidebar,
    AppSidebarChange, AppTheme, AppThemeColors, AppThemeMode, MAX_APP_THEME_NAME,
};
pub use appearance::{MachineAppearance, MachineColor};
pub use binary::{
    BINARY_HEADER_LEN, BINARY_MAGIC, BINARY_VERSION, BinaryFrame, BinaryFrameError, BinaryKind,
    PTY_INPUT_ORDINAL_BITS, PTY_INPUT_ORDINAL_MAX, PTY_INPUT_ORDINAL_SHIFT,
    PTY_INPUT_POSITION_BITS, PTY_INPUT_POSITION_MAX, PTY_INPUT_POSITION_SHIFT, PTY_INPUT_REPLY,
    SNAPSHOT_PART_HEADER_LEN, pty_input_reply_ordinal, pty_input_reply_position,
    pty_input_reply_seq,
};
pub use blob::{
    AGENT_DISPLAY_INSTRUCTIONS, Attachment, BlobDownload, BlobInfo, BlobRange, MessageImage,
    MessageImageUnavailable, UploadState, UploadTicket,
};
pub use branch_naming::{
    BranchNaming, BranchPrefixStyle, MAX_BRANCH_INSTRUCTIONS, SEMANTIC_BRANCH_TYPES,
};
pub use browser::{
    BROWSER_HOST_VERSION, BROWSER_VIEWPORT_SIDE, BrowserActor, BrowserAgentSettings,
    BrowserAppearance, BrowserButton, BrowserCallError, BrowserCallResult, BrowserDialog,
    BrowserDialogKind, BrowserFile, BrowserModifier, BrowserOp, BrowserOrientation, BrowserRequest,
    BrowserScroll, BrowserScrollTo, BrowserTabStatus, BrowserViewportPreset, MAX_BROWSER_IMAGE,
    MAX_BROWSER_RECORDING, MAX_BROWSER_RECORDING_SECS, MAX_BROWSER_TEXT, MAX_BROWSER_UPLOAD,
    MAX_BROWSER_UPLOAD_FILES, MAX_BROWSER_WAIT_MS,
};
pub use client::{ClientFrame, ClientRequest, QueueAction, QueueDirection};
pub use common::{
    ActivePlacement, AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, ApprovalQuestion,
    ApprovalQuestionOption, ComputerMove, DEFAULT_AUTO_SETTLE_DAYS, DeviceInfo, DroppedSetting,
    DroppedSettingKind, ForkRef, HarnessKind, HostSummary, Item, MAX_ACTIVE_SUBAGENTS,
    MAX_SNOOZE_PRESET_MINUTES, MAX_SNOOZE_PRESETS, MatchUnit, MessageRole, MoveFailure, MovePhase,
    MoveProject, MoveTarget, PlanStep, ProviderRetry, QUEUE_PAGE_BYTES, QUEUE_PAGE_MESSAGES,
    QueuedMessage, RestartInterruption, RuntimeMode, SettledOverride, SnoozePresetDay,
    SnoozePresetSetting, SteerMode, SuggestedPrompt, THREAD_GROUP_ID_MAX, THREAD_GROUP_NAME_MAX,
    ThreadFilter, ThreadGroup, ThreadGroupRef, ThreadLifecycleSettings, ThreadLifecycleView,
    ThreadOrderKey, ThreadPullRequestBrief, ThreadSearchHit, ThreadSearchHitKind, ThreadSection,
    ThreadSummary, ThreadTab, ThreadWait, ToolCall, ToolCallStatus, ToolStats, Topic, TurnControls,
    TurnStatus, Usage, WaitTaskKind, WorktreeRequest, context_fill_percent, default_snooze_presets,
    queue_page, trim_message,
};
pub use compaction::{
    CHECKPOINT_SCHEMA, Checkpoint, CheckpointError, CheckpointFile, CheckpointFileRole,
    CheckpointPending, CheckpointPlan, CheckpointPr, CheckpointStep, CheckpointText,
    CheckpointWorkflow, CompactionCovers, CompactionOwner, CompactionRecord, CompactionSettings,
    CompactionStatus, CompactionTrigger, NATIVE_SUMMARY_MAX_BYTES, NativeSummary,
    NativeSummarySource,
};
pub use computer_name::{
    COMPUTER_NAME_MAX_BYTES, COMPUTER_NAME_MAX_CHARS, ComputerNameError, normalize_computer_name,
};
pub use connect::*;
pub use device_providers::{
    DEVICE_PROVIDER_SLOTS_MAX, DEVICE_PROVIDER_TOKEN_MAX, DEVICE_PROVIDERS_MAX, DeviceLease,
    DeviceProviderConfig, DeviceProviderEntry, DeviceProviderSetup, DeviceProviderToken,
    EAS_SESSION_MAX_MINUTES, SIMLOCK_LEASE_MAX_MINUTES,
};
pub use devices::{
    DEVICE_FRAME_MAX_BYTES, DEVICE_FRAME_MAX_SIDE, DEVICE_HOST_LABEL_MAX, DEVICE_HOSTS_MAX,
    DEVICE_MAX_FPS, DEVICE_TEXT_MAX, DeviceHostConfig, DeviceHostState, DeviceHostView,
    DeviceInput, DeviceKey, DeviceKind, DeviceOpen, DevicePlatform, DeviceState, DeviceStreamEnd,
    DeviceSummary, DeviceTool, DeviceToolState, DeviceToolStatus, DevicesRequest,
    DevicesSettingsView, DevicesView,
};
pub use forge::*;
pub use fs::{
    DiffAgainst, DiffBaseline, FileEntry, FileEntryKind, FsBranchList, FsChange, FsChangeKind,
    FsCreateKind, FsDeleteResult, FsDiff, FsDiffCommit, FsDiffCommitList, FsDiffFile, FsDiffFiles,
    FsFileContent, FsListing, FsOmitted, FsSearchBatch, FsSearchMatch, FsTurnChanges, FsTurnFile,
    FsWriteConflict, FsWriteResult, GitFileStatus,
};
pub use git_actions::{
    GitChangeSet, GitCommitResult, GitOperation, GitPrCandidate, GitPushResult, GitPushTarget,
    GitRename, GitSettings, GitTarget, GitThreadStatus, InterruptedWorktree, MAX_GIT_PATHS,
    MissingWorktree, WorktreeRestore,
};
pub use goals::{
    GOAL_OBJECTIVE_MAX, GOAL_TURN_CAP, GoalCommand, GoalDriver, GoalHalt, GoalStatus, GoalSupport,
    ThreadGoal,
};
pub use guest::{
    GUEST_CHUNK_BYTES, GUEST_COOKIE, GUEST_LINK_TTL_HOURS, GUEST_MAX_EXCHANGE_BYTES,
    GUEST_MAX_FILES, GUEST_MAX_MESSAGE_BYTES, GUEST_MAX_PENDING_BYTES, GUEST_MAX_PENDING_REQUESTS,
    GUEST_MAX_TEXT_BYTES, GUEST_PAGE_HTML, GuestAttachment, GuestAttachmentInput, GuestLink,
    GuestLinkState, GuestMessageInput, GuestRequest, GuestSettings, GuestSharing, GuestSnapshot,
    GuestThreadView, guest_page_csp, guest_page_html, redact_guest_path,
};
pub use harness::{
    HarnessCommand, HarnessCommandKind, HarnessInstallOffer, HarnessManualReason, HarnessModel,
    HarnessModelCatalog, HarnessModelSource, HarnessModelStatus, HarnessOutputStream,
    HarnessUpdateEvent, HarnessUpdateMethod, HarnessUpdateOutcome, HarnessUpdateReason,
    HarnessVersionInfo,
};
pub use harness_setup::{
    HarnessSetupEvent, HarnessSetupInfo, HarnessSetupOutcome, HarnessSetupStep,
    HarnessSignInMethod, HarnessSignInPrompt,
};
pub use home_widgets::{HomeWidget, HomeWidgetRow, HomeWidgetsRequest, HomeWidgetsView};
pub use host_load::{
    CAPACITY_STALE_MS, HostLoad, LoadAgent, LoadEpisodes, LoadKind, LoadLevel, LoadMeasure,
    MachineCapacity,
};
pub use host_update::{
    HostUpdateEvent, HostUpdateFailure, HostUpdateStage, SelfUpdate, SelfUpdateBlock,
    SelfUpdateMethod,
};
pub use ids::{
    AttachmentId, AttachmentIdError, DeviceId, HostId, QueuedMessageId, ScheduleTaskId, SubagentId,
    TerminalId, ThreadId, TurnId,
};
pub use import::{
    ImportEvent, ImportProgress, ImportProject, ImportScan, ImportSource, ImportedSource,
    migrated_claim_key, path_keyed_source_fingerprint, path_keyed_source_key,
    path_keyed_source_size, path_source_key, source_key,
};
pub use instructions::{
    EffectiveInstructions, INSTRUCTION_LAYER_MAX_BYTES, INSTRUCTION_LAYERS_TOTAL_MAX_BYTES,
    InstructionBlock, InstructionBlockState, InstructionChannel, InstructionLayer,
    InstructionLayerRef, InstructionMergedLayer, InstructionProject, InstructionPutOutcome,
    InstructionRefusal, InstructionRevision, InstructionSecretKind, InstructionSource,
    InstructionsRequest, ThreadInstructionStatus, ThreadInstructions,
};
pub use issues::*;
pub use jira::*;
pub use journal_space::JournalSpace;
pub use local_servers::{
    LocalServer, LocalServerDiscovery, LocalServerSource, LocalServersRequest, LocalServersView,
    PreviewTunnelSettings, TUNNEL_CHUNK, TUNNEL_WINDOW, TunnelAvailability, TunnelCloseReason,
};
pub use managed_policy::{ManagedPolicySummary, ManagedUpdateMode};
pub use mcp::{
    AgentToolSettings, CouncilReviewer, CouncilSettings, McpAppCsp, McpAppDocument,
    McpAppPermissions, McpAppRef, McpAppToolInfo, McpCaller, McpConflictResolution,
    McpEnabledMatrix, McpHarnessToggle, McpImportCandidate, McpImportConflict, McpImportNotes,
    McpImportPreview, McpImportSkipped, McpMachineToggle, McpRequest, McpSecretInput,
    McpServerExpected, McpServerInput, McpServerPatch, McpServerStatusKind, McpServerView,
    McpShareApproval, McpSharePolicy, McpShareView, McpSignIn, McpSignInState, McpTestCallResult,
    McpToolInfo, McpTransportInput, McpTransportView, OutsideAgentLevel, OutsideAgentSettings,
    OutsideAgentSignIn, OutsideAgentView,
};
pub use mcp_sync::{
    McpEditDecision, McpEditQuery, McpPacketNeed, McpSealedConfirmation, McpSealedPacket,
    McpServerSync, McpServerWait, McpSyncAck, McpSyncAsk, McpSyncConflict, McpSyncConflictKind,
    McpSyncDefinition, McpSyncEntry, McpSyncHold, McpSyncMachine, McpSyncPull, McpSyncPullResponse,
    McpSyncPush, McpSyncPushResponse, McpSyncRefusal, McpSyncResolution, McpSyncState,
    McpSyncStatus,
};
pub use memory::{
    Memory, MemoryAuthor, MemoryCategory, MemoryChangeReason, MemoryDeleteScope, MemoryDeliveries,
    MemoryDelivery, MemoryDeliveryThread, MemoryDraft, MemoryExport, MemoryExportRevision,
    MemoryFilter, MemoryId, MemoryInjection, MemoryKind, MemoryOrigin, MemoryPage, MemoryPatch,
    MemoryProject, MemoryProposal, MemoryRequest, MemoryReviewDecision, MemoryRevision,
    MemoryScope, MemoryScopeInput, MemoryScopeKind, MemorySettings, MemorySettingsUpdate,
    MemorySettingsView, MemoryStartedFresh, MemoryStats, MemoryStatus, MemoryThreadView,
    MemoryTier, MemoryVerification,
};
pub use memory_identity::{
    MemoryProjectAction, MemoryProjectHint, MemoryProjectHintKind, MemoryProjectIdentity,
    MemoryProjectOutcome,
};
pub use memory_text::{
    MemoryExportFile, MemoryImportReport, MemoryImportSource, MemoryMarkdown, MemoryMarkdownApply,
    MemoryMarkdownError, MemoryMarkdownErrorCode, MemoryPreview, MemoryPreviewItem,
    MemoryPreviewSkip, MemoryTextAction, MemoryTextOutcome,
};
pub use notifications::{AgentActivity, AgentAlertSettings, AgentAlertState};
pub use project_config::{
    MAX_PROJECT_ACTIONS, PROJECT_CONFIG_FILE, ProjectAction, ProjectActionEvent, ProjectActionIcon,
    ProjectActionRun, ProjectActionSkip, ProjectActionTrigger, ProjectConfig,
    ProjectConfigDefaults, ProjectConfigOverrides, ProjectConfigTrust, ProjectConfigView,
    ProjectConfigWarning, ProjectConfigWarningKind, ProjectSettingSource, ResolvedProjectSettings,
    WorktreeSubmodules,
};
pub use project_folders::{
    PROJECT_FOLDER_NAME_MAX, PROJECT_FOLDERS_MAX, ProjectFolder, ProjectFolderAccess,
    ProjectFolderInput, ProjectFoldersRequest, ProjectFoldersView, WorktreeFolders,
};
pub use projects::{
    CloneStage, CloneState, DirectoryEntry, DirectoryListing, Project, ProjectClone,
    ProjectCloneEvent, ProjectSettings, ProjectSource,
};
pub use provider_catalog::{
    AcpRegistryAgent, AcpRegistryKind, AcpRegistryPlan, ProviderCatalogEntry, ProviderLimitation,
};
pub use proxy::*;
pub use pull_request_actions::*;
pub use pull_request_artifacts::*;
pub use pull_request_review::*;
pub use pull_request_stacks::*;
pub use relay_status::{
    ConnectSignInConflict, ConnectSignInOutcome, RelayLinkError, RelayLinkState, RelayLinkStatus,
    RelaySignIn, RelaySignInError, RelaySignInState,
};
pub use rewind::{
    PendingRewind, RewindMethod, RewindPlan, RewindSettings, RewoundPrompt, SessionRewind,
};
pub use schedules::{
    IntervalUnit, MAX_WEBHOOK_BODY_BYTES, MAX_WEBHOOK_FILTER_PATH_CHARS,
    MAX_WEBHOOK_FILTER_VALUE_CHARS, MAX_WEBHOOK_FILTERS, MAX_WEBHOOK_PLACEHOLDERS,
    ScheduleDestination, ScheduleDraft, ScheduleEvent, ScheduleRun, ScheduleRunOutcome,
    ScheduleSpec, ScheduleTask, WEBHOOK_RATE_LIMIT_PER_MINUTE, WebhookFilter, WebhookFilterOp,
    WebhookFiltered, parse_once_date, parse_schedule_time,
};
pub use secrets::{
    OnePasswordMode, OnePasswordStatus, SecretAnswer, SecretDelivery, SecretReferenceCheck,
    SecretRequest, SecretRequestField, SecretRequestStatus, SecretValues, SecretsStatus,
};
pub use server::{
    DamagedThread, DirectDevice, Event, ProtoError, ProtoErrorCode, ResponseBody, SeqEvent,
    ServerFrame, THREAD_LIFECYCLE,
};
pub use server_browser::{
    SERVER_BROWSER_NAME_MAX, SERVER_BROWSER_PROFILES_MAX, SERVER_BROWSER_TABS_MAX,
    SERVER_BROWSER_TEXT_MAX, ServerBrowserInput, ServerBrowserPrefs, ServerBrowserProfile,
    ServerBrowserRequest, ServerBrowserState, ServerBrowserStreamEnd, ServerBrowserTab,
    ServerBrowserView, TypedText,
};
pub use skills::{
    SkillBundleFile, SkillConflict, SkillConflictResolution, SkillDetail, SkillDiff, SkillDiffFile,
    SkillDisabledAction, SkillDisabledEntry, SkillDuplicate, SkillEnablement, SkillFile,
    SkillFileChange, SkillForeignEntry, SkillForeignKind, SkillHarnessAvailability,
    SkillHarnessChoice, SkillImportCandidate, SkillImportPreview, SkillInstallState,
    SkillInventory, SkillManagedAction, SkillManagedChoice, SkillManagedPreview, SkillManifest,
    SkillPackageEntry, SkillPackageTool, SkillPlace, SkillPlaceKind, SkillPlaceOwner, SkillSource,
    SkillSummary, SkillSyncAck, SkillSyncBlocked, SkillSyncConflict, SkillSyncEntry, SkillSyncPull,
    SkillSyncPullResponse, SkillSyncPush, SkillSyncPushResponse, SkillSyncState, SkillSyncStatus,
    SkillTwin, SkillVersionVector,
};
pub use subagents::{
    DEFAULT_MAX_DEPTH, DEFAULT_MAX_TOKENS, DEFAULT_MAX_TURNS, DEFAULT_MAX_WALL_TIME_SECS,
    NEW_FOLDER_WORKSPACE, NativeSubagent, NativeSubagentStatus, NativeSubagentTranscript,
    NativeTranscriptEntry, SpawnSubagentRequest, SubagentBudget, SubagentContext,
    SubagentContextKind, SubagentCredential, SubagentFileChange, SubagentIsolation,
    SubagentLanding, SubagentLandingState, SubagentLaunch, SubagentNested, SubagentProgress,
    SubagentRemote, SubagentRequest, SubagentResult, SubagentState, SubagentView,
};
pub use terminal::{
    CREDIT_MAX_BYTES, CREDIT_MAX_CHUNKS, TerminalExit, TerminalExitNotice, TerminalInfo,
    TerminalShell,
};
pub use text_generation::{
    DictationSettings, MAX_DICTATION_FIELD_CHARS, MAX_SOURCE_CONTROL_INSTRUCTIONS,
    SourceControlModelMode, SourceControlModelSetting, TextGenerationSettings,
    TextGenerationSettingsUpdate, TextGenerator, TextGeneratorDraft, TextGeneratorId,
    TextGeneratorKind, TextGeneratorPatch, TextGeneratorTestReport, TitleModelMode,
    TitleModelSetting,
};
pub use transport::{
    TransportPathKind, TransportPathState, TransportPathStatus, TransportSessionState,
    TransportStatus,
};
pub use usage::*;
pub use voice_words::{
    MAX_CLEANUP_CHARS, MAX_HEARD_AS, MAX_PREFERRED_SPELLINGS, MAX_SPELLING_CHARS,
    PreferredSpelling, TranscriptCleanup, VoiceWordsRequest, VoiceWordsView,
};
pub use workflows::{
    WORKFLOW_RUNS_PAGE_MAX, WORKFLOW_SUBJECT_MAX_CHARS, WORKFLOW_TAG_MAX_CHARS, WORKFLOW_TAGS_MAX,
    WorkflowAsk, WorkflowChangeReason, WorkflowDefinition, WorkflowEventKind, WorkflowEventTrigger,
    WorkflowPayloadField, WorkflowRequest, WorkflowRunDetail, WorkflowRunId, WorkflowRunParent,
    WorkflowRunStatus, WorkflowRunSummary, WorkflowSettings, WorkflowSettingsView,
    WorkflowSignalField, WorkflowSignalFieldKind, WorkflowSignalWait, WorkflowStepInfo,
    WorkflowStepKind, WorkflowStepRun, WorkflowStepStatus, WorkflowTrigger,
};
pub use worktrees::{
    CleanedWorktree, DEFAULT_BRANCH_PREFIX, KeptWorktree, MAX_CLEANUP_DAYS, SkippedWorktree,
    TrackedWorktree, WorktreeAccess, WorktreeCleanup, WorktreeCleanupReport, WorktreeKept,
    WorktreeOrigin, WorktreeSettings, WorktreeStatus,
};

/// Version of the wire protocol implemented by this crate.
///
/// The client sends this in [`ClientRequest::Hello`]; a daemon rejects an
/// incompatible major version with [`ProtoErrorCode::Unsupported`].
pub const PROTOCOL_VERSION: u32 = 1;
