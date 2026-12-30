import { noteAccountAnswer } from "@/features/forge/removedAccounts";
import type {
  AppAppearanceOp,
  BrowserAgentSettings,
  BrowserOp,
  ClientFrame,
  ClientRequest,
  DeviceInfo,
  DeviceStreamEnd,
  Event,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HomeWidgetsView,
  HostLoad,
  HostUpdateEvent,
  MachineAppearance,
  ProtoErrorCode,
  ResponseBody,
  SelfUpdate,
  ServerBrowserStreamEnd,
  ServerFrame,
  TerminalExitNotice,
  ThreadId,
  TransportStatus,
  TunnelCloseReason,
} from "@/gen";
import { RELAY_RESTART_CLOSE } from "./connectionStatus";
import { DaemonClock } from "./daemonClock";

/** An agent's call for a desktop app's browser tabs (ADR-148). */
export type BrowserCall = { callId: number; threadId: string; op: BrowserOp };

/** An agent reading or changing this app's theme and sidebar. */
export type AppAppearanceCall = { callId: number; op: AppAppearanceOp };

import {
  type ClientErrorKind,
  type ClientErrorSource,
  clientProto,
  clientSource,
  ReinRequestError,
} from "./errors";
import {
  emitAccountLimitsFrame,
  emitHarnessFrame,
  emitHarnessModelsFrame,
  emitHarnessSetupFrame,
  emitImportFrame,
  emitLocalServersFrame,
  emitProjectActionFrame,
  emitProjectCloneFrame,
  emitProxyFrame,
  emitScheduleFrame,
  emitUsageFrame,
} from "./frames";
import { knowsRepeat, type Offers, REPEAT_IDS, unknownGuard } from "./guards";
import { relayLink } from "./linkPace";
import { isSameComputer, type ReachedComputer } from "./reached";
import { isRepeatableRead } from "./repeatable";
import type {
  ClientOptions,
  ConnectionSnapshot,
  CursorSeed,
  EventEnvelope,
  ReadyInfo,
  Transport,
  TransportHandlers,
} from "./types";
import { deliverWorkspaceUpdate } from "./workspaceUpdates";
import { WebSocketTransport } from "./ws";

/** Requests only a daemon that reports `hello.account_limits` understands. */
const ACCOUNT_LIMIT_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "get_account_limits",
  "get_account_limits_settings",
  "set_account_limits_settings",
]);

/** Requests only a daemon that reports `hello.usage_prices` understands. */
const USAGE_PRICE_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "get_usage_prices",
  "set_usage_prices",
]);

/** Requests only a daemon that reports `hello.usage_hidden_models` understands. */
const USAGE_HIDDEN_MODEL_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "set_hidden_usage_models",
]);

/** Requests only a daemon that reports `hello.memory` understands (ADR-085). */
const MEMORY_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["memory"]);
/** Requests only a daemon that reports `hello.instructions` understands (ADR-242). */
const INSTRUCTION_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["instructions"]);
/** Requests only a daemon that reports `hello.workflows` understands (ADR-152). */
const WORKFLOW_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["workflow"]);
/** Requests only a daemon that reports `hello.thread_search` understands (ADR-110). */
const THREAD_SEARCH_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["search_threads"]);
/** Requests only a daemon that reports `hello.usage_model_merges` understands. */
const USAGE_MODEL_MERGE_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "set_usage_model_merges",
]);
/**
 * Requests only a daemon that reports `hello.connect_sign_in` takes, and only
 * on its own local socket (ADR-096).
 */
const CONNECT_SIGN_IN_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "start_connect_sign_in",
  "cancel_connect_sign_in",
]);
/** The Labs → Devices switches and the daemon's number for the change that set them (ADR-153). */
export type DevicesSwitches = { enabled: boolean; agent_tools: boolean; revision: number };

/** Requests only a daemon that reports `hello.devices` understands (ADR-153). */
const DEVICE_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["devices"]);
/** Requests only a daemon that reports `hello.project_config` understands (ADR-147). */
const PROJECT_CONFIG_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "get_project_config",
  "set_project_config_trust",
  "set_project_config_overrides",
  "get_project_config_defaults",
  "set_project_config_defaults",
  "run_project_action",
  "list_project_action_runs",
]);

function ignoresRecordingGuard(body: ClientRequest, localOnly: boolean, destination: boolean) {
  return (
    body.type === "transcribe_audio" &&
    ((body.local_only && !localOnly) || (body.speech_epoch != null && !destination))
  );
}

function removesSpeechModel(body: ClientRequest): boolean {
  return body.type === "local_speech" && body.request.type === "remove";
}

function removesPartialDownload(body: ClientRequest): boolean {
  return body.type === "local_speech" && body.request.type === "remove_partial";
}

/** The project's other folders, and a start that names some (`hello.project_folders`, ADR-278). */
function needsProjectFolders(body: ClientRequest): boolean {
  return (
    body.type === "project_folders" ||
    (body.type === "create_thread" && typeof body.worktree === "object" && body.worktree !== null)
  );
}

/**
 * A delegation that shapes its child beyond task and target
 * (`hello.subagent_launch`). An older daemon ignores the field, so a child
 * asked to do less would run with everything its parent may do. A request id
 * alone limits nothing and may go anywhere.
 */
function needsSubagentLaunch(body: ClientRequest): boolean {
  if (body.type !== "subagent" || body.request.type !== "spawn_subagent") return false;
  const { request_id: _, ...choices } = body.request.request.launch ?? {};
  return Object.values(choices).some((value) => value !== undefined && value !== false);
}

/** Requests only a daemon that reports `hello.local_servers` understands (ADR-158). */
const LOCAL_SERVER_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set(["local_servers"]);
/** Requests only a daemon that reports `hello.thread_extras` understands (ADR-112). */
const THREAD_EXTRAS_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "regenerate_thread_title",
  "move_thread_to_project",
  "turn_chat_into_project",
  "start_side_chat",
]);

/** Known agents and the public ACP registry. */
type ResponseOfAcpRegistry<T extends ClientRequest["type"]> = T extends "list_provider_catalog"
  ? Extract<ResponseBody, { type: "provider_catalog" }>
  : T extends "list_acp_registry"
    ? Extract<ResponseBody, { type: "acp_registry" }>
    : T extends "plan_acp_registry_install"
      ? Extract<ResponseBody, { type: "acp_registry_plan" }>
      : T extends "install_acp_registry_agent"
        ? Extract<ResponseBody, { type: "acp_agent" }>
        : ResponseOfRest<T>;

type ResponseOfRest<T extends ClientRequest["type"]> = T extends "thread_move_options"
  ? Extract<ResponseBody, { type: "thread_move_options" }>
  : T extends "move_thread_to_computer" | "cancel_thread_move"
    ? Extract<ResponseBody, { type: "thread_moved" }>
    : T extends "set_thread_moves_enabled"
      ? Extract<ResponseBody, { type: "thread_lifecycle_settings" }>
      : T extends "home_widgets" | "local_speech" | "project_folders"
        ? Extract<ResponseBody, { type: T }>
        : T extends "server_browser"
          ? Extract<
              ResponseBody,
              { type: "server_browser" | "server_browser_tab" | "server_browser_watch" | "ack" }
            >
          : T extends "set_machine_appearance"
            ? Extract<ResponseBody, { type: "machine_appearance" }>
            : T extends "get_secrets_status"
              ? Extract<ResponseBody, { type: "secrets_status" }>
              : T extends "check_secret_reference"
                ? Extract<ResponseBody, { type: "secret_reference_checked" }>
                : T extends "get_compaction_settings" | "set_compaction_checkpoints"
                  ? Extract<ResponseBody, { type: "compaction_settings" }>
                  : T extends "compact_thread"
                    ? Extract<ResponseBody, { type: "compact_started" }>
                    : T extends "voice_words"
                      ? Extract<ResponseBody, { type: "voice_words" | "transcription" }>
                      : ResponseOfTable<T>;

/**
 * The answer to each forge and issue tracker request, and to a capacity
 * question. A table, not more arms of the chain: one lookup covers them all,
 * so new rows make the type no deeper. A request answered with a bare `ack`
 * (`forge_remove_account`, `unlink_issue`) has no row.
 */
type AnswerTypes = {
  get_machine_capacity: "machine_capacity";
  forge_list_accounts: "forge_accounts";
  forge_add_account: "forge_account";
  forge_import_cli: "forge_account";
  forge_device_flow_start: "forge_device_flow";
  forge_device_flow_poll: "forge_device_flow_status";
  forge_detect_repo: "forge_repos";
  forge_repo_info: "forge_repo_info";
  forge_list_prs: "forge_prs";
  forge_get_pr: "forge_pr";
  forge_get_pr_diff: "forge_diff";
  forge_list_pr_comments: "forge_comments";
  forge_list_checks: "forge_checks";
  forge_rerun_checks: "forge_checks";
  forge_list_pr_commits: "forge_commits";
  forge_get_pr_lifecycle: "forge_pr_lifecycle";
  forge_apply_pr_lifecycle: "forge_pr_lifecycle_applied";
  forge_act_on_pr: "forge_pr_acted";
  forge_pr_actions: "forge_pr_actions";
  fs_find_files: "fs_files";
  fs_download: "fs_download";
  get_journal_space: "journal_space";
  reclaim_journal_space: "journal_space";
  forge_get_pr_review_tools: "forge_pr_review_tools";
  forge_list_pr_choices: "forge_pr_choices";
  forge_write_pr: "forge_pr_written";
  forge_list_pr_artifacts: "forge_pr_artifacts";
  forge_open_pr_artifact: "forge_pr_artifact_contents";
  forge_read_pr_artifact: "forge_pr_artifact_chunk";
  forge_get_pr_stack: "forge_pr_stack";
  forge_restack_prs: "forge_pr_stack_changed";
  forge_merge_pr_stack: "forge_pr_stack_changed";
  forge_reply: "forge_review_comment_posted";
  forge_comment: "forge_comment_posted";
  forge_open_pr: "forge_pr_opened";
  forge_hand_pr_to_agent: "forge_handoff";
  forge_list_issues: "forge_issues";
  forge_get_issue: "forge_issue";
  forge_create_issue: "forge_issue";
  forge_update_issue: "forge_issue";
  forge_list_issue_comments: "forge_issue_comments";
  forge_comment_issue: "forge_issue_comment_posted";
  list_issue_filters: "issue_filters";
  save_issue_filter: "issue_filters";
  delete_issue_filter: "issue_filters";
  linear_list_accounts: "linear_accounts";
  linear_connect: "linear_accounts";
  linear_list_teams: "linear_teams";
  linear_project_teams: "linear_project_teams";
  linear_set_project_team: "linear_project_teams";
  linear_list_issues: "linear_issues";
  linear_get_issue: "linear_issue";
  linear_create_issue: "linear_issue";
  linear_comment_issue: "linear_issue_comment_posted";
  jira_list_accounts: "jira_accounts";
  jira_connect: "jira_accounts";
  jira_list_projects: "jira_projects";
  jira_project_bindings: "jira_project_bindings";
  jira_set_project_binding: "jira_project_bindings";
  jira_list_issue_types: "jira_issue_types";
  jira_list_issues: "jira_issues";
  jira_get_issue: "jira_issue";
  jira_create_issue: "jira_issue";
  jira_update_issue: "jira_issue";
  jira_transition_issue: "jira_issue";
  jira_comment_issue: "jira_issue_comment_posted";
  link_issue: "thread_issue";
  list_thread_issues: "thread_issues";
  link_pull_request: "thread_pull_request";
  list_thread_pull_requests: "thread_pull_requests";
  list_pr_threads: "pr_threads";
  list_damaged_threads: "damaged_threads";
  export_damaged_thread: "damaged_thread_export";
};

type ResponseOfTable<T extends ClientRequest["type"]> = T extends keyof AnswerTypes
  ? Extract<ResponseBody, { type: AnswerTypes[T] }>
  : ResponseOfOthers<T>;

/** The MCP editor's add-only and guarded-update requests (`hello.mcp_edits`). */
function isMcpEdit(body: ClientRequest): boolean {
  return body.type === "mcp" && (body.request.type === "create" || body.request.type === "update");
}

/** Requests only a daemon that reports `hello.secrets` understands (ADR-151). */
const SECRETS_REQUESTS: ReadonlySet<ClientRequest["type"]> = new Set([
  "get_secrets_status",
  "check_secret_reference",
  "answer_secret_request",
]);

type ResponseOfOthers<T extends ClientRequest["type"]> = T extends "hello" | "list_harness_models"
  ? Extract<ResponseBody, { type: T extends "hello" ? "hello" : "harness_models" }>
  : T extends "subscribe"
    ? Extract<ResponseBody, { type: "subscribed" }>
    : T extends "list_harness_versions"
      ? Extract<ResponseBody, { type: "harness_versions" }>
      : T extends "hold_installs_for_restart"
        ? Extract<ResponseBody, { type: "install_hold" }>
        : T extends "get_harness_setup"
          ? Extract<ResponseBody, { type: "harness_setup" }>
          : T extends "pairing_confirmations"
            ? Extract<ResponseBody, { type: "pairing_confirmations" }>
            : T extends "list_hosts"
              ? Extract<ResponseBody, { type: "hosts" }>
              : T extends "list_threads"
                ? Extract<ResponseBody, { type: "threads" }>
                : T extends "search_threads"
                  ? Extract<ResponseBody, { type: "thread_search" }>
                  : T extends "get_thread"
                    ? Extract<ResponseBody, { type: "thread" }>
                    : T extends "create_thread" | "start_on_pull_request"
                      ? Extract<ResponseBody, { type: "thread_created" }>
                      : T extends "fork_thread" | "start_side_chat"
                        ? Extract<ResponseBody, { type: "thread_forked" }>
                        : T extends "move_thread_to_project" | "turn_chat_into_project"
                          ? Extract<ResponseBody, { type: "thread_moved" }>
                          : T extends "send_message"
                            ? Extract<ResponseBody, { type: "message_accepted" }>
                            : T extends "rewind_thread"
                              ? Extract<ResponseBody, { type: "rewound" }>
                              : T extends "terminal_open"
                                ? Extract<ResponseBody, { type: "terminal_opened" }>
                                : T extends "terminal_attach"
                                  ? Extract<ResponseBody, { type: "terminal_attached" }>
                                  : T extends "terminal_list"
                                    ? Extract<ResponseBody, { type: "terminals" }>
                                    : T extends "fs_list"
                                      ? Extract<ResponseBody, { type: "fs_listing" }>
                                      : T extends "fs_read"
                                        ? Extract<ResponseBody, { type: "fs_file" }>
                                        : T extends "fs_write"
                                          ? Extract<ResponseBody, { type: "fs_written" }>
                                          : T extends "fs_create" | "fs_rename"
                                            ? Extract<ResponseBody, { type: "fs_entry_created" }>
                                            : T extends "fs_delete"
                                              ? Extract<ResponseBody, { type: "fs_deleted" }>
                                              : T extends "fs_restore"
                                                ? Extract<ResponseBody, { type: "fs_restored" }>
                                                : T extends "fs_search"
                                                  ? Extract<
                                                      ResponseBody,
                                                      { type: "fs_search_started" }
                                                    >
                                                  : T extends "fs_watch"
                                                    ? Extract<ResponseBody, { type: "fs_watching" }>
                                                    : T extends "fs_diff"
                                                      ? Extract<ResponseBody, { type: "fs_diff" }>
                                                      : T extends "fs_turn_changes"
                                                        ? Extract<
                                                            ResponseBody,
                                                            { type: "fs_turn_changes" }
                                                          >
                                                        : T extends "fs_diff_files"
                                                          ? Extract<
                                                              ResponseBody,
                                                              { type: "fs_diff_files" }
                                                            >
                                                          : T extends "fs_diff_commits"
                                                            ? Extract<
                                                                ResponseBody,
                                                                { type: "fs_diff_commits" }
                                                              >
                                                            : T extends "fs_branches"
                                                              ? Extract<
                                                                  ResponseBody,
                                                                  { type: "fs_branches" }
                                                                >
                                                              : T extends "begin_upload"
                                                                ? Extract<
                                                                    ResponseBody,
                                                                    { type: "upload_started" }
                                                                  >
                                                                : T extends "commit_upload"
                                                                  ? Extract<
                                                                      ResponseBody,
                                                                      { type: "upload_committed" }
                                                                    >
                                                                  : T extends "query_upload"
                                                                    ? Extract<
                                                                        ResponseBody,
                                                                        { type: "upload_status" }
                                                                      >
                                                                    : T extends "get_blob"
                                                                      ? Extract<
                                                                          ResponseBody,
                                                                          { type: "blob" }
                                                                        >
                                                                      : T extends "resolve_message_image"
                                                                        ? Extract<
                                                                            ResponseBody,
                                                                            {
                                                                              type: "message_image";
                                                                            }
                                                                          >
                                                                        : T extends "subagent"
                                                                          ? Extract<
                                                                              ResponseBody,
                                                                              | {
                                                                                  type: "subagents";
                                                                                }
                                                                              | { type: "subagent" }
                                                                              | {
                                                                                  type: "native_subagent_transcript";
                                                                                }
                                                                              | { type: "ack" }
                                                                            >
                                                                          : T extends "mcp"
                                                                            ? ResponseBody
                                                                            : T extends "mcp_list"
                                                                              ? Extract<
                                                                                  ResponseBody,
                                                                                  {
                                                                                    type: "mcp_servers";
                                                                                  }
                                                                                >
                                                                              : T extends "mcp_upsert"
                                                                                ? Extract<
                                                                                    ResponseBody,
                                                                                    {
                                                                                      type: "mcp_server";
                                                                                    }
                                                                                  >
                                                                                : T extends "skills_list"
                                                                                  ? Extract<
                                                                                      ResponseBody,
                                                                                      {
                                                                                        type: "skills";
                                                                                      }
                                                                                    >
                                                                                  : T extends
                                                                                        | "skills_add"
                                                                                        | "skills_update"
                                                                                        | "skills_set_enabled"
                                                                                    ? Extract<
                                                                                        ResponseBody,
                                                                                        {
                                                                                          type: "skill_added";
                                                                                        }
                                                                                      >
                                                                                    : T extends
                                                                                          | "skills_import_preview"
                                                                                          | "skills_conflicts"
                                                                                          | "skills_diff"
                                                                                          | "skills_sync_now"
                                                                                      ? ResponseBody
                                                                                      : T extends "skills_import_commit"
                                                                                        ? Extract<
                                                                                            ResponseBody,
                                                                                            {
                                                                                              type: "ack";
                                                                                            }
                                                                                          >
                                                                                        : T extends "get_usage"
                                                                                          ? Extract<
                                                                                              ResponseBody,
                                                                                              {
                                                                                                type: "usage_report";
                                                                                              }
                                                                                            >
                                                                                          : T extends "get_limits"
                                                                                            ? Extract<
                                                                                                ResponseBody,
                                                                                                {
                                                                                                  type: "limits";
                                                                                                }
                                                                                              >
                                                                                            : T extends "get_account_limits"
                                                                                              ? Extract<
                                                                                                  ResponseBody,
                                                                                                  {
                                                                                                    type: "account_limits";
                                                                                                  }
                                                                                                >
                                                                                              : T extends "list_failover_options"
                                                                                                ? Extract<
                                                                                                    ResponseBody,
                                                                                                    {
                                                                                                      type: "failover_options";
                                                                                                    }
                                                                                                  >
                                                                                                : T extends "list_resets"
                                                                                                  ? Extract<
                                                                                                      ResponseBody,
                                                                                                      {
                                                                                                        type: "resets";
                                                                                                      }
                                                                                                    >
                                                                                                  : T extends
                                                                                                        | "cancel_resume"
                                                                                                        | "fail_over"
                                                                                                        | "resume_now"
                                                                                                    ? Extract<
                                                                                                        ResponseBody,
                                                                                                        {
                                                                                                          type: "resume_changed";
                                                                                                        }
                                                                                                      >
                                                                                                    : T extends
                                                                                                          | "list_proxy_profiles"
                                                                                                          | "remove_proxy_profile"
                                                                                                      ? Extract<
                                                                                                          ResponseBody,
                                                                                                          {
                                                                                                            type: "proxy_profiles";
                                                                                                          }
                                                                                                        >
                                                                                                      : T extends
                                                                                                            | "add_proxy_profile"
                                                                                                            | "update_proxy_profile"
                                                                                                            | "set_proxy_harness_override"
                                                                                                        ? Extract<
                                                                                                            ResponseBody,
                                                                                                            {
                                                                                                              type: "proxy_profile";
                                                                                                            }
                                                                                                          >
                                                                                                        : T extends "test_proxy_profile"
                                                                                                          ? Extract<
                                                                                                              ResponseBody,
                                                                                                              {
                                                                                                                type: "proxy_tested";
                                                                                                              }
                                                                                                            >
                                                                                                          : T extends "list_proxy_models"
                                                                                                            ? Extract<
                                                                                                                ResponseBody,
                                                                                                                {
                                                                                                                  type: "proxy_models";
                                                                                                                }
                                                                                                              >
                                                                                                            : T extends "apply_proxy_overrides"
                                                                                                              ? Extract<
                                                                                                                  ResponseBody,
                                                                                                                  {
                                                                                                                    type: "proxy_applied";
                                                                                                                  }
                                                                                                                >
                                                                                                              : T extends "list_proxy_limits"
                                                                                                                ? Extract<
                                                                                                                    ResponseBody,
                                                                                                                    {
                                                                                                                      type: "proxy_limits";
                                                                                                                    }
                                                                                                                  >
                                                                                                                : T extends "pick_proxy_failover"
                                                                                                                  ? Extract<
                                                                                                                      ResponseBody,
                                                                                                                      {
                                                                                                                        type: "proxy_failover";
                                                                                                                      }
                                                                                                                    >
                                                                                                                  : T extends "list_text_generators"
                                                                                                                    ? Extract<
                                                                                                                        ResponseBody,
                                                                                                                        {
                                                                                                                          type: "text_generators";
                                                                                                                        }
                                                                                                                      >
                                                                                                                    : T extends
                                                                                                                          | "add_text_generator"
                                                                                                                          | "update_text_generator"
                                                                                                                      ? Extract<
                                                                                                                          ResponseBody,
                                                                                                                          {
                                                                                                                            type: "text_generator";
                                                                                                                          }
                                                                                                                        >
                                                                                                                      : T extends "test_text_generator"
                                                                                                                        ? Extract<
                                                                                                                            ResponseBody,
                                                                                                                            {
                                                                                                                              type: "text_generator_tested";
                                                                                                                            }
                                                                                                                          >
                                                                                                                        : T extends
                                                                                                                              | "get_text_generation_settings"
                                                                                                                              | "set_text_generation_settings"
                                                                                                                          ? Extract<
                                                                                                                              ResponseBody,
                                                                                                                              {
                                                                                                                                type: "text_generation_settings";
                                                                                                                              }
                                                                                                                            >
                                                                                                                          : T extends
                                                                                                                                | "get_dictation_settings"
                                                                                                                                | "set_dictation_settings"
                                                                                                                            ? Extract<
                                                                                                                                ResponseBody,
                                                                                                                                {
                                                                                                                                  type: "dictation_settings";
                                                                                                                                }
                                                                                                                              >
                                                                                                                            : T extends "transcribe_audio"
                                                                                                                              ? Extract<
                                                                                                                                  ResponseBody,
                                                                                                                                  {
                                                                                                                                    type: "transcription";
                                                                                                                                  }
                                                                                                                                >
                                                                                                                              : T extends
                                                                                                                                    | "get_guest_sharing"
                                                                                                                                    | "share_thread_with_guest"
                                                                                                                                ? Extract<
                                                                                                                                    ResponseBody,
                                                                                                                                    {
                                                                                                                                      type: "guest_sharing";
                                                                                                                                    }
                                                                                                                                  >
                                                                                                                                : T extends
                                                                                                                                      | "get_guest_settings"
                                                                                                                                      | "set_guest_settings"
                                                                                                                                  ? Extract<
                                                                                                                                      ResponseBody,
                                                                                                                                      {
                                                                                                                                        type: "guest_settings";
                                                                                                                                      }
                                                                                                                                    >
                                                                                                                                  : T extends
                                                                                                                                        | "rename_thread"
                                                                                                                                        | "regenerate_thread_title"
                                                                                                                                    ? Extract<
                                                                                                                                        ResponseBody,
                                                                                                                                        {
                                                                                                                                          type: "thread_renamed";
                                                                                                                                        }
                                                                                                                                      >
                                                                                                                                    : T extends
                                                                                                                                          | "get_network_access"
                                                                                                                                          | "set_network_access"
                                                                                                                                      ? Extract<
                                                                                                                                          ResponseBody,
                                                                                                                                          {
                                                                                                                                            type: "network_access";
                                                                                                                                          }
                                                                                                                                        >
                                                                                                                                      : T extends
                                                                                                                                            | "list_direct_devices"
                                                                                                                                            | "revoke_direct_device"
                                                                                                                                        ? Extract<
                                                                                                                                            ResponseBody,
                                                                                                                                            {
                                                                                                                                              type: "direct_devices";
                                                                                                                                            }
                                                                                                                                          >
                                                                                                                                        : T extends "create_direct_pairing"
                                                                                                                                          ? Extract<
                                                                                                                                              ResponseBody,
                                                                                                                                              {
                                                                                                                                                type: "direct_pairing_offer";
                                                                                                                                              }
                                                                                                                                            >
                                                                                                                                          : T extends "get_acp_agent"
                                                                                                                                            ? Extract<
                                                                                                                                                ResponseBody,
                                                                                                                                                {
                                                                                                                                                  type: "acp_agent_spec";
                                                                                                                                                }
                                                                                                                                              >
                                                                                                                                            : T extends "list_acp_agents"
                                                                                                                                              ? Extract<
                                                                                                                                                  ResponseBody,
                                                                                                                                                  {
                                                                                                                                                    type: "acp_agents";
                                                                                                                                                  }
                                                                                                                                                >
                                                                                                                                              : T extends
                                                                                                                                                    | "add_acp_agent"
                                                                                                                                                    | "update_acp_agent"
                                                                                                                                                ? Extract<
                                                                                                                                                    ResponseBody,
                                                                                                                                                    {
                                                                                                                                                      type: "acp_agent";
                                                                                                                                                    }
                                                                                                                                                  >
                                                                                                                                                : T extends "probe_acp_agent"
                                                                                                                                                  ? Extract<
                                                                                                                                                      ResponseBody,
                                                                                                                                                      {
                                                                                                                                                        type: "acp_agent_probe";
                                                                                                                                                      }
                                                                                                                                                    >
                                                                                                                                                  : T extends
                                                                                                                                                        | "queue_message"
                                                                                                                                                        | "get_thread_queue"
                                                                                                                                                    ? T extends "queue_message"
                                                                                                                                                      ? Extract<
                                                                                                                                                          ResponseBody,
                                                                                                                                                          {
                                                                                                                                                            type: "queue_updated";
                                                                                                                                                          }
                                                                                                                                                        >
                                                                                                                                                      : Extract<
                                                                                                                                                          ResponseBody,
                                                                                                                                                          {
                                                                                                                                                            type: "thread_queue";
                                                                                                                                                          }
                                                                                                                                                        >
                                                                                                                                                    : Extract<
                                                                                                                                                        ResponseBody,
                                                                                                                                                        {
                                                                                                                                                          type: "ack";
                                                                                                                                                        }
                                                                                                                                                      >;

export type ResponseOf<T extends ClientRequest["type"]> = T extends "memory"
  ? Extract<
      ResponseBody,
      {
        type:
          | "memory_item"
          | "memory_page"
          | "memory_revisions"
          | "memory_thread"
          | "memory_settings"
          | "memory_stats"
          | "memory_export"
          | "memory_deleted";
      }
    >
  : T extends "get_project_config" | "set_project_config_trust" | "set_project_config_overrides"
    ? Extract<ResponseBody, { type: "project_config" }>
    : T extends "get_project_config_defaults" | "set_project_config_defaults"
      ? Extract<ResponseBody, { type: "project_config_defaults" }>
      : T extends "run_project_action"
        ? Extract<ResponseBody, { type: "project_action_run" }>
        : T extends "list_project_action_runs"
          ? Extract<ResponseBody, { type: "project_action_runs" }>
          : T extends "list_harness_commands"
            ? Extract<ResponseBody, { type: "harness_commands" }>
            : T extends "thread_goal"
              ? Extract<ResponseBody, { type: "thread_goal" }>
              : T extends "list_worktrees"
                ? Extract<ResponseBody, { type: "worktrees" }>
                : T extends "clear_worktrees"
                  ? Extract<ResponseBody, { type: "worktrees_cleared" }>
                  : T extends "switch_thread_harness"
                    ? Extract<ResponseBody, { type: "thread_switched" }>
                    : T extends "get_worktree_settings" | "set_worktree_settings"
                      ? Extract<ResponseBody, { type: "worktree_settings" }>
                      : T extends "get_worktree_cleanup"
                        ? Extract<ResponseBody, { type: "worktree_cleanup" }>
                        : T extends "rewind_plan"
                          ? Extract<ResponseBody, { type: "rewind_plan" }>
                          : T extends "get_rewind_settings" | "set_rewind_settings_enabled"
                            ? Extract<ResponseBody, { type: "rewind_settings" }>
                            : T extends "get_git_settings" | "set_git_fork_prs_enabled"
                              ? Extract<ResponseBody, { type: "git_settings" }>
                              : T extends
                                    | "get_account_limits_settings"
                                    | "set_account_limits_settings"
                                ? Extract<ResponseBody, { type: "account_limits_settings" }>
                                : T extends
                                      | "get_usage_prices"
                                      | "set_usage_prices"
                                      | "set_hidden_usage_models"
                                  ? Extract<ResponseBody, { type: "usage_prices" }>
                                  : T extends "set_usage_model_merges"
                                    ? Extract<ResponseBody, { type: "usage_model_merges" }>
                                    : T extends
                                          | "get_agent_alert_settings"
                                          | "set_agent_alert_settings"
                                      ? Extract<ResponseBody, { type: "agent_alert_settings" }>
                                      : T extends
                                            | "get_thread_lifecycle_settings"
                                            | "set_thread_lifecycle_settings"
                                            | "set_thread_groups_enabled"
                                        ? Extract<
                                            ResponseBody,
                                            { type: "thread_lifecycle_settings" }
                                          >
                                        : T extends "terminal_shells"
                                          ? Extract<ResponseBody, { type: "terminal_shells" }>
                                          : T extends "get_relay_status"
                                            ? Extract<ResponseBody, { type: "relay_status" }>
                                            : T extends "start_connect_sign_in"
                                              ? Extract<ResponseBody, { type: "connect_sign_in" }>
                                              : T extends
                                                    | "prepare_host_update"
                                                    | "commit_host_update"
                                                    | "cancel_host_update"
                                                ? Extract<ResponseBody, { type: "host_update" }>
                                                : T extends "enhance_prompt"
                                                  ? Extract<
                                                      ResponseBody,
                                                      { type: "prompt_enhanced" }
                                                    >
                                                  : T extends "set_computer_name"
                                                    ? Extract<
                                                        ResponseBody,
                                                        { type: "computer_name" }
                                                      >
                                                    : ResponseOfAcpRegistry<T>;

/**
 * Every event the daemon sends without journaling it. Its `seq` is where the
 * connection already stands, not a new record, so it must not advance a cursor
 * or be dropped by sequence deduplication: an app that is up to date would
 * ignore the change.
 *
 * `transientEvents.test.ts` compares this list with the daemon's source. An
 * `error` is left out on purpose: the daemon journals a thread's errors.
 */
export const TRANSIENT_EVENTS: ReadonlySet<Event["type"]> = new Set<Event["type"]>([
  "forge_checks_updated",
  "fs_changed",
  "fs_changed_batch",
  "fs_search_batch",
  "hosts_changed",
  "mcp_apps_changed",
  "mcp_server_status",
  "mcp_share_approval_requested",
  "mcp_share_approval_resolved",
  "mcp_sync_changed",
  "mcp_tool_called",
  "memory_changed",
  "skill_folder_kept",
  "skills_changed",
  // Only this one: `subagent_spawned` and `subagent_finished` are journaled.
  "subagent_updated",
  "sync_status",
  "workflow_changed",
]);

/** Whether an event carries no position of its own ({@link TRANSIENT_EVENTS}). */
export function isTransientEvent(event: Event): boolean {
  return TRANSIENT_EVENTS.has(event.type);
}

/** Live inputs to the notifier and rewind toast that a snapshot cannot reproduce. */
function isNotificationEvent(event: Event): boolean {
  return (
    event.type === "approval_requested" ||
    event.type === "approval_resolved" ||
    event.type === "turn_started" ||
    event.type === "turn_completed" ||
    event.type === "error" ||
    event.type === "thread_upserted" ||
    event.type === "rewind_fell_back"
  );
}

type Pending = {
  id: number;
  body: ClientRequest;
  /** Last acknowledgement of an upload chunk sent ahead of this request. */
  uploadAckAt?: number;
  resolve: (body: ResponseBody) => void;
  reject: (error: ReinRequestError) => void;
  timer: ReturnType<typeof setTimeout>;
};

/** Errors produced by a dropped connection, as opposed to a daemon answer. */
const DISCONNECTED = new WeakSet<ReinRequestError>();

/**
 * Whether a failed request may still have run on the daemon: no answer came
 * back because it timed out, the connection dropped, or it never got onto a
 * socket. A daemon's own refusal is never one of these.
 */
export function outcomeUnknown(error: unknown): boolean {
  if (!(error instanceof ReinRequestError)) return false;
  if (DISCONNECTED.has(error)) return true;
  const kind = (error.proto as { client?: { kind?: string } }).client?.kind;
  return kind !== undefined && UNKNOWN_OUTCOME_KINDS.has(kind);
}

/**
 * Whether a failed request certainly never reached the daemon: there was no
 * socket to write it to, or the handshake it waited for never finished. A
 * request cut off after it was written is not one of these.
 */
export function neverDispatched(error: unknown): boolean {
  if (!(error instanceof ReinRequestError) || DISCONNECTED.has(error)) return false;
  const kind = (error.proto as { client?: { kind?: string } }).client?.kind;
  return kind === "notConnected" || kind === "handshakeTimeout";
}

const UNKNOWN_OUTCOME_KINDS = new Set([
  "requestTimeout",
  "notConnected",
  "handshakeTimeout",
  "closed",
  "sendFailed",
]);

/**
 * Actions sent wrapped in `once` to a daemon that reports
 * `hello.idempotent_actions` (ADR-210): the daemon runs each action id once
 * and answers a later copy with the first one's answer, so a copy resent
 * after a drop never lands on top of a change another device made since.
 *
 * A permission mode change is not here: it is never resent. A copy of a
 * raise that never arrived would still land after a change made meanwhile
 * on another device, so its outcome is left unknown instead. Nor is `snooze`:
 * the daemon takes no snooze inside `once`, and a bare second copy would put
 * a thread back to sleep that was woken elsewhere since.
 */
const ONCE_ACTIONS = new Set<ClientRequest["type"]>([
  "pin_thread",
  "unpin_thread",
  "settle_thread",
  "unsettle_thread",
  "archive_thread",
  "unarchive_thread",
  "set_thread_tab",
  "rename_thread",
  "set_thread_model",
  "set_thread_reasoning_effort",
  "set_thread_fast",
  "set_thread_auto_settle",
  "set_thread_continue_after_restart",
  "interrupt",
  "respond_approval",
]);

/** A fresh id for one action sent wrapped in `once` (ADR-210). */
function newActionId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `act_${crypto.randomUUID()}`;
  }
  return `act_${Date.now().toString(36)}_${Math.random().toString(36).slice(2)}_${Math.random().toString(36).slice(2)}`;
}

/** The type of the action `body` carries, looking inside a `once` copy (ADR-210). */
function onceRequestType(body: ClientRequest): ClientRequest["type"] {
  return body.type === "once" ? body.request.type : body.type;
}

/** Reads that can wait behind a large, partially reassembled reply. */
function bulkRead(type: ClientRequest["type"]): boolean {
  return (
    type === "get_thread" ||
    type === "list_threads" ||
    type === "get_blob" ||
    type === "export_damaged_thread" ||
    type === "fs_download"
  );
}

/** Upload control replies also queue behind reads on the same session. */
function waitsForBulk(type: ClientRequest["type"]): boolean {
  return (
    bulkRead(type) || type === "begin_upload" || type === "query_upload" || type === "commit_upload"
  );
}

/** Later blob ranges can queue behind the same traffic as their bytes. */
function defaultRequestMs(body: ClientRequest, timeoutMs: number): number {
  return body.type === "get_blob" && (body.range?.offset ?? 0) > 0
    ? Math.max(timeoutMs, 30_000)
    : timeoutMs;
}

/** Whether `body` is sent wrapped in `once` to a daemon that takes it (ADR-210). */
export function sentOnce(body: ClientRequest): boolean {
  return ONCE_ACTIONS.has(body.type);
}

/**
 * Requests that are safe to send a second time: the reads `repeatable.ts`
 * names, a request whose id the daemon knows from the first copy (`REPEAT_IDS`:
 * a start, a message, a side question), and, only to a daemon that reports
 * `hello.idempotent_actions`, the thread actions, a Stop
 * that names the turn it meant and an approval answer, each sent wrapped in
 * `once` (ADR-210). An older daemon would apply a second copy on top of a
 * change made since, stop the turn that took the first one's place, or refuse
 * an answer it took.
 */
export function isIdempotent(body: ClientRequest, hello: Offers): boolean {
  if (REPEAT_IDS[body.type]) return knowsRepeat(body, hello);
  const idempotentActions = hello.idempotent_actions === true;
  // A Stop that names no turn could stop the next one, or end a wait.
  if (body.type === "interrupt") return idempotentActions && body.turn_id !== undefined;
  if (ONCE_ACTIONS.has(body.type)) return idempotentActions;
  return isRepeatableRead(body);
}

/**
 * A wake inside this window of a fresh connect attempt is ignored.
 *
 * Browser wakes arrive in bursts (online, then focus, then visibility), and
 * `retryImmediately` would otherwise tear down a socket that is still
 * opening and start the same attempt again.
 */
const WAKE_MIN_ATTEMPT_MS = 1_000;

/**
 * The first retry after a drop. Most drops are a blip (a relay restart, a
 * tunnel hiccup), so the first attempt comes almost at once; later ones
 * follow the jittered exponential backoff (ADR-092).
 */
const FIRST_RETRY_MS = 25;
/**
 * A connection that stayed up this long resets the backoff when it drops. A
 * shorter one keeps counting, so a link that keeps dropping right after the
 * handshake backs off instead of reconnecting every 250 ms.
 */
const STABLE_CONNECTION_MS = 30_000;
/** How many runs of a daemon before the present one are remembered (`goesOnFrom`). */
const EARLIER_RUNS = 32;
/** No frame for this long and the client asks the daemon something cheap. */
const IDLE_PROBE_MS = 10_000;
/** No frame at all for this long and the socket is treated as dead. */
const LIVENESS_DEAD_MS = 15_000;
/** Allow slow daemon work, but control traffic alone cannot sustain a session. */
const BUSY_LIMIT_MS = 60_000;
/** A large reply can take over a minute to cross a 64 kbit/s relay. */
const BULK_READ_LIMIT_MS = 120_000;
const BULK_PROGRESS_MS = 25_000;
/**
 * The same two checks for a connection kept in the background (ADR-115): a
 * computer whose threads are listed but not open. Its daemon still sends every
 * thread change, so a quiet link is rare; probing it six times less often keeps
 * N computers from costing N times the idle traffic. Brought to the front, it
 * probes at once if it has been quiet longer than the foreground allows.
 */
export const BACKGROUND_IDLE_PROBE_MS = 60_000;
const BACKGROUND_DEAD_MS = 75_000;
/**
 * How often the shown latency is refreshed on a busy link, when the
 * transport does not report its own round trip (`rtt_ms`). An idle link
 * gets it from the liveness probe anyway.
 */
const LATENCY_REFRESH_MS = 15_000;
/**
 * A second `sessionExpired` within this long of the first is a loop, not a
 * one-off: it reconnects with the normal backoff instead of at once.
 */
const SESSION_EXPIRY_WINDOW_MS = 5_000;
/** How long a wake probe (foreground, network change) waits for an answer. */
const WAKE_PROBE_MS = 3_000;
/**
 * A page hidden at least this long counts as a resume from the background
 * when it is shown again: its socket may have died without a close, so the
 * transport races a replacement beside it (ADR-113). A shorter switch only
 * probes. The phone shell's own resume event follows the same rule when it
 * says how long the app was away (Android, ADR-221), and counts as long when
 * it does not.
 */
export const LONG_BACKGROUND_MS = 10_000;
/** A frame this recent proves the link alive; a wake needs no probe then. */
const WAKE_FRESH_MS = 1_000;
/** Fallback when the online push is missed and no other relay socket is open. */
const OFFLINE_HOST_POLL_MS = 180_000;
/** A relay may accept opens before the daemon has registered after a restart. */
const RELAY_REGISTRATION_GRACE_MS = 8_000;
/**
 * A liveness check that runs this much later than it was due means the
 * device slept or the tab was frozen: probe before deciding, since the
 * silence was this device's, not the link's.
 */
const SLEEP_GAP_MS = 5_000;
/**
 * A relay restart is retried after a random wait in this window so daemons
 * (which jitter 0–800 ms) re-register before clients re-dial (ADR-089, ADR-178).
 */
const RELAY_RESTART_MIN_JITTER_MS = 800;
const RELAY_RESTART_MAX_JITTER_MS = 2_200;
/**
 * A DOM event the remote store dispatches when this device signs in to
 * rein-connect: a client that stopped for a sign-out dials again.
 */
export const CREDENTIALS_CHANGED_EVENT = "rein-credentials-changed";
/**
 * Close kinds that say only that the link went, not why. A close with one of
 * these keeps a more specific reason the same socket reported before it
 * closed; any other typed close replaces whatever was recorded (ADR-092:
 * the newest evidence wins).
 */
const GENERIC_CLOSE_KINDS = new Set([
  "closed",
  "socketClosed",
  "allPathsClosed",
  "noSecurePath",
  "noAnswer",
  "transportFailed",
]);
/** Close kinds that retrying cannot fix until this device signs in again. */
const CREDENTIAL_STOP_KINDS = new Set(["relaySignedOut"]);
/** A DOM event the mobile shell dispatches when the app comes to the foreground. */
export const APP_RESUMED_EVENT = "rein-app-resumed";
/**
 * Both phone shells signal a network change. Android also reports a lifted
 * background block (Doze, app standby, Data Saver), which the WebView's own
 * `online` event misses (ADR-221). Handled like `online`.
 */
export const NETWORK_CHANGED_EVENT = "rein-network-changed";

/**
 * How long the app was away, as the shell's resume event says
 * (`detail.pausedMs`), or null when it does not say: an older shell, or
 * the launch's own resume (ADR-221).
 */
export function appPausedMs(event: globalThis.Event): number | null {
  const detail: unknown = (event as CustomEvent<unknown>).detail;
  if (typeof detail !== "object" || detail === null) return null;
  const paused = (detail as { pausedMs?: unknown }).pausedMs;
  return typeof paused === "number" && Number.isFinite(paused) && paused >= 0 ? paused : null;
}

/**
 * Characters of one outgoing frame sent per chunk.
 *
 * 96K characters stay below a framed transport's 512 KiB even when every one
 * is three UTF-8 bytes; JSON escaping in the envelope adds at most a factor of
 * two on ASCII text.
 */
const OUTBOUND_CHUNK_CHARS = 96 * 1024;

/** This app's version, as it introduces itself to the daemon. */
export const APP_VERSION = "2.10.0";

const DEFAULT_DEVICE: DeviceInfo = {
  device_id: "web",
  name: "rein web",
  platform: "web",
  app_version: APP_VERSION,
};

/** This client's own rein version, as it tells daemons in `hello`. */
export const CLIENT_VERSION = DEFAULT_DEVICE.app_version;

/**
 * Closes that retrying cannot fix: the person has to pair again, be let in,
 * or update one side. 4402 is the secure transport's "unsupported" close.
 */
const FATAL_CLOSE_CODES = new Map<number, { kind: ClientErrorKind; code: ProtoErrorCode }>([
  [4401, { kind: "unauthorized", code: "unauthorized" }],
  [4402, { kind: "unsupportedVersion", code: "unsupported" }],
  [4403, { kind: "forbidden", code: "forbidden" }],
]);

/**
 * The protocol client: request/response correlation, ordered event delivery,
 * and reconnection with exponential backoff and resume metadata.
 *
 * All protocol knowledge lives here and in `projection.ts`; components only
 * consume the store.
 */
/**
 * Splits `text` into pieces of at most `size` UTF-16 code units, never
 * between the two halves of a surrogate pair: a lone half would serialise as
 * an unpaired `\ud83d` escape that the daemon's JSON parser rejects.
 */
export function chunkText(text: string, size: number): Array<[number, string, boolean]> {
  const pieces: string[] = [];
  let start = 0;
  while (start < text.length) {
    let end = Math.min(text.length, start + size);
    if (end < text.length && end - start > 1) {
      const code = text.charCodeAt(end - 1);
      if (code >= 0xd800 && code <= 0xdbff) end -= 1;
    }
    pieces.push(text.slice(start, end));
    start = end;
  }
  return pieces.map((piece, index) => [index, piece, index === pieces.length - 1]);
}

/** How long a first subscribe waits for a saved cursor before going live. */
const CURSOR_SEED_WAIT_MS = 250;

/** `promise`'s value, or null when it takes longer than `ms` or fails. */
function withDeadline<T>(promise: Promise<T | null>, ms: number): Promise<T | null> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(null), ms);
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      () => {
        clearTimeout(timer);
        resolve(null);
      },
    );
  });
}

/**
 * A hello's `self_update` with the release a later push named instead
 * (ADR-138); unchanged when no push came. A push that withdraws the release
 * (`null`) leaves none.
 */
export function withAvailableVersion(
  selfUpdate: SelfUpdate | null,
  pushed: { version: string | null } | undefined,
): SelfUpdate | null {
  if (!selfUpdate || pushed === undefined) return selfUpdate;
  const { available_version: _before, ...rest } = selfUpdate;
  return pushed.version ? { ...rest, available_version: pushed.version } : rest;
}

/** `type` (wifi, cellular, …) is missing in desktop browsers. */
type NetworkInfo = EventTarget & { readonly type?: string };

/** The Network Information API's object, where the browser has one. */
function networkInformation(): NetworkInfo | null {
  if (typeof navigator === "undefined") return null;
  const connection = (navigator as Navigator & { connection?: unknown }).connection;
  return connection && typeof (connection as EventTarget).addEventListener === "function"
    ? (connection as NetworkInfo)
    : null;
}

/** A view's failure must not interrupt the session or silence other views. */
function emit<T>(listeners: Iterable<(value: T) => void>, value: T): void {
  for (const listener of listeners) {
    try {
      listener(value);
    } catch {
      // Errors can include the frame or credentials.
      console.error("ReinClient listener failed");
    }
  }
}

/** A device an agent put in, or took off, its thread's Device tab (ADR-153). */
export type DevicePanelChange = { threadId: ThreadId; deviceId: string; open: boolean };

export class ReinClient {
  private readonly options: Required<
    Pick<ClientOptions, "url" | "transportLabel" | "requestTimeoutMs">
  > &
    ClientOptions;
  private readonly device: DeviceInfo;
  private readonly statusListeners = new Set<(snapshot: ConnectionSnapshot) => void>();
  private readonly eventListeners = new Set<(event: EventEnvelope) => void>();
  private readonly binaryListeners = new Set<(data: ArrayBuffer) => void>();
  private readonly terminalListeners = new Set<(notice: TerminalExitNotice) => void>();
  private readonly readyListeners = new Set<(info: ReadyInfo) => void>();
  private readonly hostUpdateListeners = new Set<(event: HostUpdateEvent) => void>();
  private readonly harnessListeners = new Set<(event: HarnessUpdateEvent) => void>();
  private readonly harnessSetupListeners = new Set<(event: HarnessSetupEvent) => void>();
  private readonly availableListeners = new Set<(version: string | null) => void>();
  private readonly threadGroupsListeners = new Set<(enabled: boolean) => void>();
  private readonly threadMovesListeners = new Set<(enabled: boolean) => void>();
  private readonly damagedThreadsListeners = new Set<(count: number) => void>();
  /** A count of unreadable threads that came before its hello's ready was sent. */
  private heldDamaged: number | undefined;
  /** This computer's Labs → Devices switch; `null` from a daemon without devices (ADR-153). */
  private devicesNow: boolean | null = null;
  private readonly devicesListeners = new Set<(enabled: boolean | null) => void>();
  /** Both Labs → Devices switches and the change that set them, once heard this session. */
  private devicesSwitchesNow: DevicesSwitches | null = null;
  private readonly devicesSwitchesListeners = new Set<(switches: DevicesSwitches | null) => void>();
  private readonly deviceStreamEndListeners = new Set<
    (ended: { streamId: number; reason: DeviceStreamEnd }) => void
  >();
  private readonly devicePanelListeners = new Set<(change: DevicePanelChange) => void>();
  /**
   * Between a hello and the ready it leads to (the subscribe and its replay
   * run in between), an availability push is held here instead of heard
   * (ADR-138): the ready carries it, so no listener hears a push that the
   * older hello then overrides. `undefined` while no push came.
   */
  private heldAvailable: { version: string | null } | undefined;
  /** The machine's load warnings, newest first said (ADR-140). */
  private hostLoadNow: HostLoad | null = null;
  private readonly hostLoadListeners = new Set<(load: HostLoad) => void>();
  private holdingAvailable = false;
  private readonly appearanceListeners = new Set<(appearance: MachineAppearance) => void>();
  /** A colour push held for the ready, like `heldAvailable` (ADR-150). */
  private heldAppearance: MachineAppearance | undefined;
  private readonly pending = new Map<number, Pending>();
  /** The server frame being joined from chunks, if any. */
  private receivedChunk: { index: number; text: string; at: number } | null = null;

  private transport:
    | (Transport & { hasFreshPacket?: () => boolean; readonly relayOnly?: boolean })
    | null = null;
  private frameId = 0;
  /**
   * Highest sequence actually delivered to listeners.
   *
   * Deduplication uses this, not the audited boundary: a frame can arrive
   * after the subscribe reply yet still be one the daemon queued for this
   * socket, and it must not be dropped just because the reply named a head
   * that covers it.
   */
  private lastSeq = 0;
  /**
   * Highest journal position the daemon has acknowledged serving (or skipping)
   * for this client.
   *
   * A first connect asks from the live edge, so the answer's head is history
   * this client deliberately did not want; remembering it separately keeps a
   * later reconnect from replaying that range, without using it to discard
   * frames that arrive live after the reply.
   */
  private ackSeq = 0;
  /**
   * The daemon run (`hello.daemon_boot_id`) that issued the two cursors above, once
   * its subscribe was answered; null when none is known. A new hello never changes it:
   * the daemon that comes back has to say itself whether it still has what that run
   * wrote (ADR-325).
   */
  private cursorBootId: string | null = null;
  /** This socket's subscribe was accepted: the cursors above are this daemon run's. */
  private subscribeAccepted = false;
  /** That answer's journal ends before the cursor asked from: what was read above it is gone. */
  private historyReplaced = false;
  /** Events between socket open and the subscribe reply, sorted on flush. */
  private replaying = false;
  private replayBuffer: EventEnvelope[] = [];
  /** The first subscribe went live here, even if its replacement serves a later head. */
  private supersededReplayThrough: number | null = null;
  /** The id of the subscribe answer this socket is still owed, if any. */
  private subscribeId: number | null = null;
  /** `since_seq` of that subscribe; null means it started at the live edge. */
  private subscribeSince: number | null = null;
  /** The journal the cursors above belong to, from the last `hello`. */
  private journalId: string | null = null;
  /** A saved cursor the first subscribe may resume from (ADR-094). */
  private cursorSeed: Promise<CursorSeed | null> | null = null;
  private cursorSeedState: { settled: boolean; value: CursorSeed | null } = {
    settled: false,
    value: null,
  };
  /** The daemon skipped the gap this socket's subscribe asked for. */
  private skippedReplay = false;
  private attempt = 0;
  /** Mockable wall-clock start of the in-flight connect attempt. */
  private attemptStartedAt = 0;
  private relayOffline = false;
  private firstRelayRefusalAt: number | null = null;
  private relayOnly = false;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  /** The next idle-liveness check, and when it was due. */
  private livenessTimer: ReturnType<typeof setTimeout> | null = null;
  private livenessDueAt: number | null = null;
  /** Mockable wall-clock time of the last frame of any kind on this socket. */
  private lastInboundAt = 0;
  /** Last application frame before an unanswered probe on a healthy path. */
  private busySince: number | null = null;
  /** A liveness or wake probe is waiting for its answer. */
  private probing = false;
  /** When the last `sessionExpired` close came, to tell a one-off from a loop. */
  private lastExpiryAt: number | null = null;
  /** The latency refresh, running while liveness does. */
  private latencyTimer: ReturnType<typeof setInterval> | null = null;
  /** Kept in the background (ADR-115): slower liveness, no latency refresh. */
  private background = false;
  /** Set while the app is put away; see {@link holdRetries}. */
  private retryNeeded: (() => boolean) | null = null;
  /** A dial was due and held back. */
  private retryHeld = false;
  /** What needs the connection meanwhile; see {@link needLink}. */
  private linkUsers = 0;
  /** When the shown latency was last measured (ms). */
  private latencyAt = 0;
  /** The transport reports its own round trip, so no request is spent on it. */
  private transportRtt = false;
  /** When the current socket finished its handshake, for the backoff reset. */
  private onlineAt: number | null = null;
  /** Failed attempts before the current handshake; restored on a quick drop. */
  private attemptBeforeOnline = 0;
  /** Retry as soon as the browser says the network or the app is back. */
  private wakeListenersInstalled = false;
  private readonly onWake = (): void => this.wake();
  /** A network change: the paths may be gone, re-dial them. */
  private readonly onNetworkWake = (event: globalThis.Event): void => {
    relayLink.networkChanged(event);
    this.wake({ redial: true });
  };
  /**
   * `navigator.connection` also fires for new speed estimates (`rtt`,
   * `downlink`), often while a slow dial is still under way. Only another
   * `type` is a network change. Anything else at most probes a finished
   * session, which re-dials if nothing answers, and leaves a dial alone.
   */
  private readonly onNetworkInfoChange = (event: globalThis.Event): void => {
    const type = this.networkInfo?.type;
    if (type !== this.networkType) {
      this.networkType = type;
      this.onNetworkWake(event);
    } else if (this.handshaken) {
      this.wake();
    }
  };
  /**
   * The phone app came back to the foreground (ADR-113). A short trip (the
   * photo picker, a permission dialog, the sign-in browser) only probes, as
   * a short page switch does; a long or unknown absence races a replacement
   * socket beside each path (ADR-221).
   */
  private readonly onAppResumed = (event: globalThis.Event): void => {
    const away = appPausedMs(event);
    if (away !== null && away < LONG_BACKGROUND_MS) this.wake();
    else this.wake({ redial: true, resume: true });
  };
  /** When the page was last hidden, for {@link LONG_BACKGROUND_MS}. */
  private hiddenAt: number | null = null;
  /**
   * Numbers each socket attempt. Events carry the number of the socket they
   * came from, so one from a socket that was already replaced never
   * overwrites what the current one says.
   */
  private socketSeq = 0;
  /** The socket whose report the recorded error is, for the close rule. */
  private errorSeq = 0;
  /** `navigator.connection`, while the client listens to its changes. */
  private networkInfo: NetworkInfo | null = null;
  /** Its last seen `type`, to tell a handoff from a new speed estimate. */
  private networkType: string | undefined;
  /** The transport reported `degraded`: it is re-dialing within its grace. */
  private transportDegraded = false;
  private readonly onVisibilityChange = (): void => {
    if (typeof document === "undefined") return;
    if (document.visibilityState !== "visible") {
      this.hiddenAt ??= Date.now();
      return;
    }
    const hiddenFor = this.hiddenAt === null ? 0 : Date.now() - this.hiddenAt;
    this.hiddenAt = null;
    if (hiddenFor >= LONG_BACKGROUND_MS) this.wake({ redial: true, resume: true });
    else this.wake();
  };
  private stopped = false;
  private fatal = false;
  /**
   * The transport closed because this device is signed out and it had no
   * other path: automatic retries wait for a sign-in or the person's Retry.
   */
  private suspended = false;
  private readonly onCredentialsChanged = (): void => {
    if (this.suspended && !this.stopped) this.reconnectNow();
  };
  private socketOpen = false;
  /** True once hello and the subscribe replay finished on this socket. */
  private handshaken = false;
  /** Numbers each hello, so one that was replaced stops where it is. */
  private helloSeq = 0;
  private helloSent = false;
  private holdingSubscribeFinish = false;
  private deferredSubscribeResult: Extract<ServerFrame, { kind: "response" }>["result"] | null =
    null;
  private readonly helloSentListeners = new Set<() => void>();
  private readonly handshakeWaiters = new Set<{
    resolve: () => void;
    reject: (error: ReinRequestError) => void;
    timer: ReturnType<typeof setTimeout>;
  }>();
  private readonly helloSentWaiters = new Set<{
    resolve: () => void;
    reject: (error: ReinRequestError) => void;
    timer: ReturnType<typeof setTimeout>;
  }>();
  private everReady = false;
  /** Whether a ready was emitted; a hello cut off before its own does not count. */
  private readySent = false;
  /**
   * The journal changed or the daemon skipped a gap, and no ready has said so
   * yet. Kept across attempts: the cursors already moved past what was lost,
   * so the next socket's subscribe resumes as if nothing were missing.
   */
  private snapshotPending = false;
  /**
   * Whether the daemon answers the account-limit requests (`hello.account_limits`).
   * An older daemon cannot parse them and replies with an error the client
   * cannot match to its request, so they are refused here instead of waiting
   * out the timeout.
   */
  private accountLimitsSupported = false;
  /** Whether the daemon keeps custom model prices (`hello.usage_prices`). */
  private usagePricesSupported = false;
  /** Whether the daemon keeps hidden usage models (`hello.usage_hidden_models`). */
  private usageHiddenModelsSupported = false;
  /** Whether the daemon speaks the memory protocol (`hello.memory`). */
  private memorySupported = false;
  private instructionsSupported = false;
  /** Whether the daemon runs workflows (`hello.workflows`, ADR-152). */
  private workflowsSupported = false;
  /** Whether the daemon merges usage models (`hello.usage_model_merges`). */
  private usageModelMergesSupported = false;
  /** Whether the daemon searches message text (`hello.thread_search`, ADR-110). */
  private threadSearchSupported = false;
  /**
   * Whether the daemon deduplicates a resent message by its client message id
   * (`hello.client_message_ids`, ADR-093). Kept from the last hello while the
   * connection is down, so a send made offline knows what the daemon was.
   */
  private clientMessageIdsSupported = false;
  /**
   * Whether this connection may ask the daemon to sign its computer in
   * (`hello.connect_sign_in`, ADR-096).
   */
  private connectSignInSupported = false;
  /**
   * Whether the daemon filters other threads' transcript detail on request
   * (`hello.thread_watch`, ADR-114).
   */
  private threadWatchSupported = false;
  /** A watermark that arrived while a subscribe replay was held. */
  private heldWatermark = 0;
  /** The threads a subscribe names as followed (`followThreads`, ADR-114). */
  private followedThreads: (() => readonly string[]) | null = null;
  /** Whether the daemon answers the thread extras (`hello.thread_extras`, ADR-112). */
  private threadExtrasSupported = false;
  /** Whether the daemon reads `rein.json` (`hello.project_config`, ADR-147). */
  private projectConfigSupported = false;
  /** Whether the daemon keeps a project's other folders (`hello.project_folders`, ADR-278). */
  private projectFoldersSupported = false;
  /** Whether the daemon reads a delegation's launch choices (`hello.subagent_launch`). */
  private subagentLaunchSupported = false;
  private promptEnhancementSupported = false;
  /** Whether the daemon keeps spellings and a cleanup model for dictation (`hello.voice_words`, ADR-282). */
  private voiceWordsSupported = false;
  /** Whether the daemon lists dev servers and tunnels to them (`hello.local_servers`). */
  private localServersSupported = false;
  /** Whether the daemon keeps phone widgets (`hello.home_widgets`, ADR-276). */
  private homeWidgetsSupported = false;
  /** Whether the daemon runs speech models itself (`hello.local_speech`). */
  private localSpeechSupported = false;
  private localSpeechPartials = false;
  private localSpeechGuard = false;
  private speechEpochs = false;

  /** Older hosts may report a local choice without enforcing local_only. */
  get hasSpeechStatus(): boolean {
    return this.localSpeechSupported;
  }

  get honorsLocalOnly(): boolean {
    return this.localSpeechGuard;
  }

  /** Check before uploading, and again at request time after a reconnect. */
  get keepsSpeechLocal(): boolean {
    return this.localSpeechGuard && this.speechEpochs;
  }

  private readonly homeWidgetsListeners = new Set<(view: HomeWidgetsView) => void>();
  /** Whether the daemon lets its agents use this app's browser (`hello.browser_agent`, ADR-148). */
  private browserAgentSupported = false;
  /** Whether the computer can host a browser of its own (`hello.server_browser`, ADR-283). */
  private serverBrowserSupported = false;
  private readonly serverBrowserListeners = new Set<() => void>();
  private readonly serverBrowserEndListeners = new Set<
    (ended: { streamId: number; reason: ServerBrowserStreamEnd }) => void
  >();
  /** Whether the daemon's agents may ask about this app's look (`hello.app_appearance`). */
  private appAppearanceSupported = false;
  private readonly appAppearanceListeners = new Set<(call: AppAppearanceCall) => void>();
  private readonly browserCallListeners = new Set<(call: BrowserCall) => void>();
  private readonly browserAgentListeners = new Set<(settings: BrowserAgentSettings) => void>();
  private readonly tunnelClosedListeners = new Set<
    (closed: { streamId: number; reason: TunnelCloseReason }) => void
  >();
  /** This socket reached ready and its daemon connection is still open. */
  private sessionLive = false;
  /** Stream ids can be reused after reconnect. Track the actual replies instead. */
  private downloadReplies = new WeakSet<ResponseBody>();
  private readonly sessionEndListeners = new Set<() => void>();
  private readonly stopListeners = new Set<() => void>();
  /** Whether the daemon stores a computer colour (ADR-150). */
  private machineAppearanceSupported = false;
  /** Whether the daemon reads `op://` references and opens secret cards (ADR-151). */
  private secretsSupported = false;
  /** Whether the daemon answers `fs_search_cancel` (`hello.fs_search_cancel`, ADR-209). */
  private fsSearchCancelSupported = false;
  private fsFindFilesSupported = false;
  /** Whether file and branch lists come in parts (`hello.search_details`, ADR-314). */
  private searchDetailsSupported = false;
  private fsDownloadSupported = false;
  /** Whether a person can act on pull requests from here (`hello.pr_actions`, ADR-266). */
  private prActionsSupported = false;
  /** Whether the daemon says how much space its history takes (`hello.journal_space`, ADR-263). */
  private journalSpaceSupported = false;
  /** Whether a webhook task keeps its filters (`hello.schedule_filters`, ADR-268). */
  private scheduleFiltersSupported = false;
  private restartQuestionsSupported = false;
  private queueRevisionsSupported = false;
  private sideChatStartIdsSupported = false;
  private damagedCountsSupported = false;
  private scheduleRevisionSupported = false;
  private projectOverrideFieldsSupported = false;
  /** Whether a new Linear or Jira issue names where it should go (ADR-324). */
  private issueCreateExpectationsSupported = false;
  /** Whether the daemon answers the MCP editor's `create`/`update` (`hello.mcp_edits`). */
  private mcpEditsSupported = false;
  /** Whether the daemon reads a thread's newest turns first (`hello.thread_tail`, ADR-229). */
  private threadTailSupported = false;
  /** The last hello, for what a request depends on (`guards.ts`). */
  private lastHello: Offers = {};
  /** Every computer that answered here, for {@link numberOf}. */
  private readonly computers: ReachedComputer[] = [];
  /** The number of the one this socket reached. */
  private reachedComputer = 0;
  /** The same as the listeners know it: a request made before they do is for the one before. */
  private knownComputer = 0;
  /** The last hello the listeners know, for {@link knownComputer}. */
  private knownHello: Offers = {};
  /** Another one each time a daemon whose run says nothing may not be the one before. */
  private lostMark = "";
  terminalPaste = false;
  terminalPasteAck = false;
  workspaceUpdatesSupported = false;
  /** Whether a diff names the version of the file it was made from (`hello.diff_etags`). */
  diffEtagsSupported = false;
  private longPushSupported = false;
  /**
   * Whether a Stop naming its turn and an approval answer may be resent after
   * a drop (`hello.idempotent_actions`, ADR-210).
   */
  private idempotentActionsSupported = false;
  /**
   * The daemon process this session's hello came from (`hello.daemon_boot_id`).
   * Its once-ledger is in memory, so an action resent to another process
   * could run twice (ADR-210).
   */
  private daemonBootIdNow: string | null = null;
  /**
   * Whether the daemon answers `ping` ahead of running requests
   * (`hello.ping`, ADR-204). Without it the probe asks `list_hosts`, which
   * waits behind whatever request the daemon is running.
   */
  private pingSupported = false;
  /** How far the daemon's clock runs from this device's (`hello.daemon_now`). */
  private readonly clock = new DaemonClock();
  private snapshot: ConnectionSnapshot;
  private readonly transportFactory: (context: {
    url: string;
    token: string | null;
    attempt: number;
  }) => Transport;

  constructor(options: ClientOptions = {}) {
    this.options = {
      ...options,
      url: options.url ?? "ws://127.0.0.1:47800/ws",
      transportLabel: options.transportLabel ?? "direct",
      requestTimeoutMs: options.requestTimeoutMs ?? 10_000,
    };
    this.device = options.device ?? DEFAULT_DEVICE;
    this.transportFactory =
      options.transportFactory ?? ((context) => new WebSocketTransport(context.url, context.token));
    this.snapshot = {
      status: "connecting",
      attempt: 0,
      transport: this.options.transportLabel,
      lastConnectedAt: null,
      lastEventAt: null,
      latencyMs: null,
      error: null,
    };
  }

  /**
   * Offers a cursor saved with this device's threads (ADR-094). The first
   * subscribe waits briefly for it and resumes from it when the daemon's
   * journal is the one it was saved from; a later reconnect uses its own.
   */
  seedCursor(seed: Promise<CursorSeed | null>): void {
    if (this.everReady) return;
    this.cursorSeed = seed;
    const state = { settled: false, value: null as CursorSeed | null };
    this.cursorSeedState = state;
    void seed.then(
      (value) => {
        if (this.cursorSeedState === state) {
          state.settled = true;
          state.value = value;
        }
      },
      () => {
        if (this.cursorSeedState === state) {
          state.settled = true;
          state.value = null;
        }
      },
    );
  }

  /**
   * The journal position this client has caught up to, for saving with its threads,
   * and the daemon run that issued it.
   */
  cursor(): { journalId: string | null; seq: number; bootId?: string } {
    return {
      journalId: this.journalId,
      seq: Math.max(this.lastSeq, this.ackSeq),
      ...(this.cursorBootId === null ? {} : { bootId: this.cursorBootId }),
    };
  }

  start(): void {
    this.stopped = false;
    this.fatal = false;
    this.suspended = false;
    this.installWakeListeners();
    // A fresh start is a first connect: nothing has failed yet.
    this.setSnapshot({
      status: "connecting",
      attempt: 0,
      error: null,
      downSince: null,
      lastClose: null,
      transportDetail: null,
    });
    this.openSocket();
  }

  stop(): void {
    this.stopped = true;
    this.endSession();
    emit([...this.stopListeners], undefined);
    this.handshaken = false;
    this.helloSent = false;
    this.holdingSubscribeFinish = false;
    this.deferredSubscribeResult = null;
    this.removeWakeListeners();
    this.clearReconnect();
    this.stopLiveness();
    const stoppedError = new ReinRequestError(clientProto("internal", "stopped"));
    this.settleHandshakeWaiters(stoppedError);
    this.settleHelloSentWaiters(stoppedError);
    this.rejectPending(stoppedError);
    this.socketSeq += 1;
    this.transport?.close();
    this.transport = null;
    this.socketOpen = false;
    this.onlineAt = null;
    this.setSnapshot({ status: "offline", nextRetryAt: null });
  }

  /** Drops the session, if there is one, and dials again: the next hello starts afresh. */
  renewSession(): void {
    if (this.socketOpen && this.handshaken) this.abandonTransport(this.transport, 1000, "renewed");
  }

  /** Reset the backoff budget after the user asks to retry. */
  reconnectNow(): void {
    this.clearReconnect();
    this.stopped = false;
    this.fatal = false;
    this.suspended = false;
    // `stop()` removed the wake listeners; a manual Reconnect starts a live
    // client again, so put them back (installing twice is a no-op).
    this.installWakeListeners();
    if (this.socketOpen && this.handshaken) {
      this.attempt = 0;
      // The socket believes it is up: ask the daemon instead of tearing a
      // working session down, and reconnect only if nothing answers.
      this.probeLink(WAKE_PROBE_MS, true);
      return;
    }
    // The link is still down until the handshake finishes. Keep the reason
    // and the time it went down, so the banner goes on saying what is wrong
    // ("retrying") instead of vanishing while this attempt runs.
    this.setSnapshot({ status: "connecting", attempt: 0, nextRetryAt: null });
    // A second hello on a half-open handshake would share the first one's
    // subscribe cursor and replay buffer. Retire that attempt before retrying.
    const previous = this.transport;
    this.socketSeq += 1;
    if (this.socketOpen) this.clearSession(1000, "retry");
    // After `clearSession`, which gives a short-lived connection its count back.
    this.attempt = 0;
    previous?.close();
    this.transport = null;
    this.openSocket();
  }

  getSnapshot(): ConnectionSnapshot {
    return this.snapshot;
  }

  onStatus(listener: (snapshot: ConnectionSnapshot) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  onEvent(listener: (event: EventEnvelope) => void): () => void {
    this.eventListeners.add(listener);
    return () => this.eventListeners.delete(listener);
  }

  /**
   * Delivers raw binary frames (PTY output, blob chunks, acks).
   *
   * The protocol header is feature-owned so the client stays a byte pipe; see
   * `lib/client/binary.ts` and `features/attachments/frames.ts` for decoders.
   */
  onBinary(listener: (data: ArrayBuffer) => void): () => void {
    this.binaryListeners.add(listener);
    return () => this.binaryListeners.delete(listener);
  }

  /**
   * Progress of updates of this connection's machine (ADR-095). Per client,
   * because an update of another machine runs on its own short-lived client.
   */
  onHostUpdateEvent(listener: (event: HostUpdateEvent) => void): () => void {
    this.hostUpdateListeners.add(listener);
    return () => this.hostUpdateListeners.delete(listener);
  }

  /**
   * Harness update output of this connection's machine (ADR-138), whether
   * or not it is the computer in front: Settings → Providers follows other
   * machines' updates on clients of their own.
   */
  onHarnessEvent(listener: (event: HarnessUpdateEvent) => void): () => void {
    this.harnessListeners.add(listener);
    return () => this.harnessListeners.delete(listener);
  }

  /**
   * Harness install and sign-in progress of this connection's machine
   * (ADR-116), in front or not: Settings → Harnesses installs missing
   * agents on other machines over clients of their own (ADR-161).
   */
  onHarnessSetupEvent(listener: (event: HarnessSetupEvent) => void): () => void {
    this.harnessSetupListeners.add(listener);
    return () => this.harnessSetupListeners.delete(listener);
  }

  /**
   * The newest release this connection's machine would install changed
   * after its hello (ADR-138): `null` when there is none any more. An older
   * daemon never sends it; its hello stays the answer.
   */
  onHostUpdateAvailable(listener: (version: string | null) => void): () => void {
    this.availableListeners.add(listener);
    return () => this.availableListeners.delete(listener);
  }

  /**
   * This connection's machine's load warnings changed after its hello
   * (ADR-140). An older daemon never sends it.
   */
  onHostLoad(listener: (load: HostLoad) => void): () => void {
    this.hostLoadListeners.add(listener);
    return () => this.hostLoadListeners.delete(listener);
  }

  /**
   * This machine's Thread groups switch changed after its hello (ADR-145),
   * from this device or another. An older daemon never sends it.
   */
  /**
   * This computer's Labs → Devices switch (ADR-153): `true` or `false` from a
   * daemon with the device hub, `null` before the first hello and from an
   * older daemon.
   */
  get devices(): boolean | null {
    return this.devicesNow;
  }

  /** The Devices switch changed, by a push or a new hello. */
  onDevicesChanged(listener: (enabled: boolean | null) => void): () => void {
    this.devicesListeners.add(listener);
    return () => this.devicesListeners.delete(listener);
  }

  /** Records the Devices switch this client set or heard, and tells listeners. */
  noteDevicesEnabled(enabled: boolean | null): void {
    if (this.devicesNow === enabled) return;
    this.devicesNow = enabled;
    emit([...this.devicesListeners], enabled);
  }

  /**
   * Both Labs → Devices switches with the daemon's number for the change
   * that set them, or `null` until this session heard them (ADR-153).
   */
  get devicesSwitches(): DevicesSwitches | null {
    return this.devicesSwitchesNow;
  }

  /** The switches changed, or a new session forgot them. */
  onDevicesSwitchesChanged(listener: (switches: DevicesSwitches | null) => void): () => void {
    this.devicesSwitchesListeners.add(listener);
    return () => this.devicesSwitchesListeners.delete(listener);
  }

  /**
   * Records switches this client read, saved or was pushed, unless it has
   * already heard a later change: answers and pushes can arrive out of
   * order, and the older one must not win. Returns whether it applied.
   */
  noteDevicesSwitches(next: DevicesSwitches): boolean {
    const now = this.devicesSwitchesNow;
    if (now && next.revision < now.revision) return false;
    this.devicesSwitchesNow = next;
    this.noteDevicesEnabled(next.enabled);
    emit([...this.devicesSwitchesListeners], next);
    return true;
  }

  /** A device screen this client watched stopped coming (ADR-153). */
  onDeviceStreamEnded(
    listener: (ended: { streamId: number; reason: DeviceStreamEnd }) => void,
  ): () => void {
    this.deviceStreamEndListeners.add(listener);
    return () => this.deviceStreamEndListeners.delete(listener);
  }

  /** An agent opened a device in its thread's Device tab, or closed it (ADR-153). */
  onDevicePanel(listener: (change: DevicePanelChange) => void): () => void {
    this.devicePanelListeners.add(listener);
    return () => this.devicePanelListeners.delete(listener);
  }

  onThreadGroupsChanged(listener: (enabled: boolean) => void): () => void {
    this.threadGroupsListeners.add(listener);
    return () => this.threadGroupsListeners.delete(listener);
  }
  onThreadMovesChanged(listener: (enabled: boolean) => void): () => void {
    this.threadMovesListeners.add(listener);
    return () => this.threadMovesListeners.delete(listener);
  }

  /**
   * Another number of threads this connection's computer cannot read, also after a
   * repair on another device (`hello.thread_recovery_counts`, ADR-325). A count that
   * came before the ready of its hello is in that ready.
   */
  onDamagedThreadsChanged(listener: (count: number) => void): () => void {
    this.damagedThreadsListeners.add(listener);
    return () => this.damagedThreadsListeners.delete(listener);
  }

  /**
   * This connection's computer changed its colour after its hello
   * (ADR-150). An older daemon never sends it.
   */
  onMachineAppearance(listener: (appearance: MachineAppearance) => void): () => void {
    this.appearanceListeners.add(listener);
    return () => this.appearanceListeners.delete(listener);
  }

  /** Subscribes to ephemeral terminal exit notices. */
  onTerminalEvent(listener: (notice: TerminalExitNotice) => void): () => void {
    this.terminalListeners.add(listener);
    return () => this.terminalListeners.delete(listener);
  }

  /**
   * Call the returned function when this chunk is acknowledged. During
   * handoff the engine can replay an entire upload window ahead of a read.
   * Later chunks must never keep an older request alive.
   */
  trackUploadChunk(): () => void {
    const transport = this.transport;
    const before = this.frameId;
    return () => {
      if (!transport || transport !== this.transport || before === this.frameId) return;
      const now = Date.now();
      for (const pending of this.pending.values()) {
        if (pending.id > before) pending.uploadAckAt = now;
      }
    };
  }

  /** Sends one binary frame, such as PTY input or a blob chunk. */
  sendBinary(data: Uint8Array | ArrayBuffer): void {
    if (!this.socketOpen || !this.transport) {
      throw new ReinRequestError(clientProto("internal", "notConnected"));
    }
    this.transport.send(data);
  }

  /**
   * Sends one JSON frame, split into `chunk` envelopes when it is too large
   * for one transport frame.
   *
   * A long prompt is the reason this exists: the paired transport refuses a
   * frame over 512 KiB and closes the session. The daemon joins the pieces
   * back into the exact original text and handles it once, so nothing is
   * shortened or sent twice.
   */
  private sendFrame(text: string, id: number): void {
    const transport = this.transport;
    if (!transport) return;
    if (text.length <= OUTBOUND_CHUNK_CHARS) {
      transport.send(text);
      return;
    }
    for (const [index, piece, last] of chunkText(text, OUTBOUND_CHUNK_CHARS)) {
      transport.send(JSON.stringify({ id, chunk: { index, last, data: piece } }));
    }
  }

  onReady(listener: (info: ReadyInfo) => void): () => void {
    this.readyListeners.add(listener);
    return () => this.readyListeners.delete(listener);
  }

  /**
   * Fires right after `hello` (and any pipelined `subscribe`) hits the wire on
   * a newly opened socket so callers can pipeline read-only bootstrap RPCs like
   * `list_threads` in the same flight (ADR-178).
   */
  onHelloSent(listener: () => void): () => void {
    this.helloSentListeners.add(listener);
    return () => this.helloSentListeners.delete(listener);
  }

  /**
   * Tells every ready listener about a handshake that already happened
   * (ADR-115): a connection kept in the background comes to the front
   * already connected, and what binds to the front's client (memory, usage,
   * workspace watches) reads its daemon then, as after a handshake. It is
   * no reconnect: nothing was missed on this connection.
   */
  replayReady(info: ReadyInfo): void {
    const replay: ReadyInfo = { ...info, reconnected: false, snapshotRequired: false };
    emit([...this.readyListeners], replay);
  }

  /**
   * Whether the daemon last reached can leave out the transcript detail of
   * threads this client does not follow (`watch_threads`, ADR-114). `false`
   * before the first hello and for an older daemon, which sends everything.
   */
  get threadWatch(): boolean {
    return this.threadWatchSupported;
  }

  /**
   * Names the threads every subscribe on this client follows (ADR-114). Each
   * reconnect's subscribe carries the set read at that moment, so the
   * daemon's replay of the gap leaves out other threads' transcript detail,
   * exactly as its live stream does once the set is known. Sent only to a
   * daemon that reports `thread_watch`.
   */
  followThreads(provider: () => readonly string[]): void {
    this.followedThreads = provider;
  }

  /**
   * Whether the daemon last reached deduplicates a resent message by its
   * client message id (ADR-093). `false` before the first hello.
   */
  get clientMessageIds(): boolean {
    return this.clientMessageIdsSupported;
  }

  /**
   * Whether the daemon last reached lets this connection sign its computer
   * in to rein-connect (ADR-096). `false` before the first hello, for an
   * older daemon, and for a session from another device.
   */
  get connectSignIn(): boolean {
    return this.connectSignInSupported;
  }

  /**
   * Whether the daemon last reached regenerates titles, moves threads and
   * starts side chats (ADR-112). `false` before the first hello and for an
   * older daemon.
   */
  get threadExtras(): boolean {
    return this.threadExtrasSupported;
  }

  /**
   * Whether the daemon last reached reads `rein.json` and runs its actions
   * (ADR-147). `false` before the first hello and for an older daemon.
   */
  get projectConfig(): boolean {
    return this.projectConfigSupported;
  }

  /**
   * Whether the daemon last reached keeps a project's other repositories and
   * folders and lets a worktree start choose among them (ADR-278). `false`
   * before the first hello and for an older daemon.
   */
  get projectFolders(): boolean {
    return this.projectFoldersSupported;
  }

  /**
   * Whether the daemon last reached keeps preferred spellings and a cleanup
   * model for dictation (ADR-282). `false` before the first hello and for an
   * older daemon, which must not be asked `voice_words`.
   */
  get voiceWords(): boolean {
    return this.voiceWordsSupported;
  }

  /**
   * Whether the daemon last reached takes a delegated child's title, role,
   * stricter mode, plan mode, configured agent and request id. `false` before
   * the first hello and for an older daemon.
   */
  get subagentLaunch(): boolean {
    return this.subagentLaunchSupported;
  }

  /**
   * Whether the daemon last reached answers the MCP editor's `create` and
   * `update`, which never overwrite or bring back a server changed
   * elsewhere. `false` before the first hello and for an older daemon.
   */
  get mcpEdits(): boolean {
    return this.mcpEditsSupported;
  }

  /**
   * Whether the daemon last reached answers `get_thread` with `tail_turns`
   * and `before_seq` (ADR-229), so a long thread opens at its newest turns.
   * `false` before the first hello and for an older daemon.
   */
  get threadTail(): boolean {
    return this.threadTailSupported;
  }

  /**
   * Whether the daemon last reached finds files by name (`fs_find_files`,
   * ADR-256). `false` before the first hello and for an older daemon, whose
   * folders are listed one by one instead.
   */
  get fsFindFiles(): boolean {
    return this.fsFindFilesSupported;
  }

  /**
   * Whether the daemon last reached answers `get_journal_space` (ADR-263).
   * `false` before the first hello and for an older daemon, which cannot
   * parse it: nothing is offered there.
   */
  get journalSpace(): boolean {
    return this.journalSpaceSupported;
  }

  /**
   * Whether the daemon last reached keeps a webhook task's filters (ADR-268).
   * `false` before the first hello and for an older daemon, which would drop
   * them and run the task for every delivery: none are offered there.
   */
  get scheduleFilters(): boolean {
    return this.scheduleFiltersSupported;
  }

  get restartQuestions(): boolean {
    return this.restartQuestionsSupported;
  }

  /**
   * Whether the daemon last reached compares the version of a queued message that an
   * action names, and says which send a row came from (ADR-325).
   */
  get queueRevisions(): boolean {
    return this.queueRevisionsSupported;
  }

  /** Whether a side question asked again under its id is asked once (ADR-325). */
  get sideChatStartIds(): boolean {
    return this.sideChatStartIdsSupported;
  }

  get scheduleRevision(): boolean {
    return this.scheduleRevisionSupported;
  }

  get projectOverrideFields(): boolean {
    return this.projectOverrideFieldsSupported;
  }

  /** Whether the daemon last reached compares a new issue's destination (ADR-324). */
  get issueCreateExpectations(): boolean {
    return this.issueCreateExpectationsSupported;
  }

  /**
   * Whether the daemon last reached lists files while it still scans, and
   * branches in pages (ADR-314). `false` before the first hello and for an
   * older daemon, which is sent neither field.
   */
  get searchDetails(): boolean {
    return this.searchDetailsSupported;
  }

  /**
   * Whether the daemon last reached streams a workspace file (`fs_download`,
   * ADR-256). `false` before the first hello and for an older daemon, which
   * sends only files that fit one frame.
   */
  get fsDownload(): boolean {
    return this.fsDownloadSupported;
  }

  /**
   * Whether the daemon last reached merges, reviews and starts work on pull
   * requests (ADR-266). `false` before the first hello and for an older
   * daemon, which cannot parse the requests: nothing is offered there.
   */
  get prActions(): boolean {
    return this.prActionsSupported;
  }

  /**
   * Whether the daemon last reached takes a resent Stop or approval answer
   * as the first one (ADR-210). `false` before the first hello and for an
   * older daemon.
   */
  get idempotentActions(): boolean {
    return this.idempotentActionsSupported;
  }

  /**
   * Whether the daemon last reached keeps the person's instruction layers
   * (ADR-242). `false` before the first hello and for an older daemon.
   */
  get instructions(): boolean {
    return this.instructionsSupported;
  }

  /**
   * Whether the daemon last reached lists a thread's dev servers and opens
   * preview tunnels (ADR-158). `false` before the first hello and for an
   * older daemon.
   */
  get browserAgent(): boolean {
    return this.browserAgentSupported;
  }

  /** An agent's call for the browser tabs this app hosts (ADR-148). */
  onBrowserCall(listener: (call: BrowserCall) => void): () => void {
    this.browserCallListeners.add(listener);
    return () => this.browserCallListeners.delete(listener);
  }

  /**
   * Whether the daemon last reached lets its agents read and change this
   * app's theme and sidebar. `false` for an older daemon, which must not be
   * sent an `app_appearance` request: it cannot parse one.
   */
  get appAppearance(): boolean {
    return this.appAppearanceSupported;
  }

  /** An agent's call about this app's theme and sidebar. */
  onAppAppearanceCall(listener: (call: AppAppearanceCall) => void): () => void {
    this.appAppearanceListeners.add(listener);
    return () => this.appAppearanceListeners.delete(listener);
  }

  /** Whether this computer answers `server_browser` requests (ADR-283). */
  get serverBrowser(): boolean {
    return this.serverBrowserSupported;
  }

  /** The computer's own browser changed: read it again to see what (ADR-283). */
  onServerBrowserChanged(listener: () => void): () => void {
    this.serverBrowserListeners.add(listener);
    return () => this.serverBrowserListeners.delete(listener);
  }

  /** A tab of the computer's own browser this client watched stopped coming. */
  onServerBrowserStreamEnded(
    listener: (ended: { streamId: number; reason: ServerBrowserStreamEnd }) => void,
  ): () => void {
    this.serverBrowserEndListeners.add(listener);
    return () => this.serverBrowserEndListeners.delete(listener);
  }

  /** The computer's agent browser setting changed, from any device (ADR-148). */
  onBrowserAgentChanged(listener: (settings: BrowserAgentSettings) => void): () => void {
    this.browserAgentListeners.add(listener);
    return () => this.browserAgentListeners.delete(listener);
  }

  get localServers(): boolean {
    return this.localServersSupported;
  }

  /**
   * The computer's home-screen widgets changed (ADR-276). Not replayed: a
   * reconnecting client reads the list again.
   */
  onHomeWidgets(listener: (view: HomeWidgetsView) => void): () => void {
    this.homeWidgetsListeners.add(listener);
    return () => this.homeWidgetsListeners.delete(listener);
  }

  /**
   * Whether this client reaches its daemon over the plain loopback socket:
   * the daemon runs on this computer, so its servers open as `localhost`.
   */
  get sameComputer(): boolean {
    return this.options.transportLabel === "direct";
  }

  /**
   * Whether `localhost` on this device is the daemon's `localhost`, so its
   * dev servers load here without a forward (ADR-205). A WSL distro is the
   * same computer, but under WSL's default NAT networking Windows reaches it
   * only through localhost relaying, which a Windows server on the same port
   * wins; its servers go through the tunnel instead.
   */
  get sharesLoopback(): boolean {
    return this.options.sharesLoopback ?? this.sameComputer;
  }

  /** Whether this client talks to the demo's mock daemon, not a real one. */
  get isMock(): boolean {
    return this.options.transportLabel === "mock";
  }

  /**
   * The daemon connection behind this client ended: its socket closed, a new
   * one replaced it, or the client stopped. Whatever lived on that connection
   * (preview tunnels, ADR-158) is gone. A `degraded` path that keeps its
   * encrypted session is not an end: the daemon still holds the connection.
   */
  onSessionEnd(listener: () => void): () => void {
    this.sessionEndListeners.add(listener);
    return () => this.sessionEndListeners.delete(listener);
  }

  /** The client was stopped for good (its computer was removed or replaced). */
  onStop(listener: () => void): () => void {
    this.stopListeners.add(listener);
    return () => this.stopListeners.delete(listener);
  }

  /** Is the stream still on the connection that answered this request? */
  ownsDownload(reply: ResponseBody): boolean {
    return this.downloadReplies.has(reply);
  }

  private endSession(): void {
    // Before the check: a reply can arrive just before the session is live.
    this.downloadReplies = new WeakSet();
    if (!this.sessionLive) return;
    this.sessionLive = false;
    emit([...this.sessionEndListeners], undefined);
  }

  /** A preview tunnel this client opened closed (ADR-158). */
  onTunnelClosed(
    listener: (closed: { streamId: number; reason: TunnelCloseReason }) => void,
  ): () => void {
    this.tunnelClosedListeners.add(listener);
    return () => this.tunnelClosedListeners.delete(listener);
  }

  /**
   * Sends one request. Requests wait for the hello handshake (and its
   * subscribe replay) to finish instead of racing it, and an idempotent
   * request that is cut off by a dropped connection is sent again after each
   * reconnect until its deadline. Other writes are never replayed: they may
   * already have been applied.
   *
   * A request belongs to the computer that was reached when it was made. A plain
   * address can come back with another one, which never gets it (ADR-321), and what it
   * depends on is asked of the daemon that is there when it is written (`guards.ts`).
   * Only the hello, the subscribe and the list asked for along with them go to whoever
   * answers: they say who it is.
   */
  async request<T extends ClientRequest["type"]>(
    body: Extract<ClientRequest, { type: T }>,
    options: {
      timeoutMs?: number;
      pipelineAfterHello?: boolean;
      /**
       * For a caller that knows more than which computer the request was made for, which
       * is always asked: whether it may still go. Asked right before every copy is written.
       */
      isForDaemon?: () => boolean;
      /**
       * The {@link computer} that work of more than one request began with: this step is
       * for that one, also when another has answered since.
       */
      computer?: number;
    } = {},
  ): Promise<ResponseOf<T>> {
    if (body.type === "hello" || body.type === "subscribe") {
      return this.dispatch(body, options);
    }
    // 0 before the first hello: whoever answers that is the one it is for.
    let madeFor = options.pipelineAfterHello ? 0 : (options.computer ?? this.knownComputer);
    const madeWith = this.knownHello;
    // An explicit application deadline (e.g. an install hold) stays fixed.
    const fixed = options.timeoutMs !== undefined;
    const slack = fixed ? 0 : (this.transport?.slackMs?.() ?? 0);
    const timeoutMs =
      (options.timeoutMs ?? defaultRequestMs(body, this.options.requestTimeoutMs)) + slack;
    const started = Date.now();
    const deadline = started + timeoutMs;
    if (options.pipelineAfterHello) {
      await this.untilHelloSent(timeoutMs);
    } else {
      await this.untilHandshaken(timeoutMs);
    }
    if (ACCOUNT_LIMIT_REQUESTS.has(body.type) && !this.accountLimitsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "accountLimitsUnsupported"));
    }
    if (USAGE_PRICE_REQUESTS.has(body.type) && !this.usagePricesSupported) {
      throw new ReinRequestError(clientProto("unsupported", "usagePricesUnsupported"));
    }
    if (USAGE_HIDDEN_MODEL_REQUESTS.has(body.type) && !this.usageHiddenModelsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "usageHiddenModelsUnsupported"));
    }
    if (MEMORY_REQUESTS.has(body.type) && !this.memorySupported) {
      throw new ReinRequestError(clientProto("unsupported", "memoryUnsupported"));
    }
    if (INSTRUCTION_REQUESTS.has(body.type) && !this.instructionsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "instructionsUnsupported"));
    }
    if (WORKFLOW_REQUESTS.has(body.type) && !this.workflowsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "workflowsUnsupported"));
    }
    if (THREAD_SEARCH_REQUESTS.has(body.type) && !this.threadSearchSupported) {
      throw new ReinRequestError(clientProto("unsupported", "threadSearchUnsupported"));
    }
    if (USAGE_MODEL_MERGE_REQUESTS.has(body.type) && !this.usageModelMergesSupported) {
      throw new ReinRequestError(clientProto("unsupported", "usageModelMergesUnsupported"));
    }
    if (CONNECT_SIGN_IN_REQUESTS.has(body.type) && !this.connectSignInSupported) {
      throw new ReinRequestError(clientProto("unsupported", "connectSignInUnsupported"));
    }
    if (body.type === "enhance_prompt" && !this.promptEnhancementSupported) {
      throw new ReinRequestError(clientProto("unsupported", "promptEnhancementUnsupported"));
    }
    if (THREAD_EXTRAS_REQUESTS.has(body.type) && !this.threadExtrasSupported) {
      throw new ReinRequestError(clientProto("unsupported", "threadExtrasUnsupported"));
    }
    if (DEVICE_REQUESTS.has(body.type) && this.devicesNow === null) {
      throw new ReinRequestError(clientProto("unsupported", "devicesUnsupported"));
    }
    if (PROJECT_CONFIG_REQUESTS.has(body.type) && !this.projectConfigSupported) {
      throw new ReinRequestError(clientProto("unsupported", "projectConfigUnsupported"));
    }
    if (needsProjectFolders(body) && !this.projectFoldersSupported) {
      throw new ReinRequestError(clientProto("unsupported", "projectFoldersUnsupported"));
    }
    if (needsSubagentLaunch(body) && !this.subagentLaunchSupported) {
      throw new ReinRequestError(clientProto("unsupported", "subagentLaunchUnsupported"));
    }
    if (LOCAL_SERVER_REQUESTS.has(body.type) && !this.localServersSupported) {
      throw new ReinRequestError(clientProto("unsupported", "localServersUnsupported"));
    }
    if (body.type === "home_widgets" && !this.homeWidgetsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "homeWidgetsUnsupported"));
    }
    if (body.type === "app_appearance" && !this.appAppearanceSupported) {
      throw new ReinRequestError(clientProto("unsupported", "appAppearanceUnsupported"));
    }
    if (
      (body.type === "local_speech" && !this.localSpeechSupported) ||
      (removesPartialDownload(body) && !this.localSpeechPartials)
    ) {
      throw new ReinRequestError(clientProto("unsupported", "localSpeechUnsupported"));
    }
    if (
      (removesSpeechModel(body) && !this.localSpeechGuard) ||
      ignoresRecordingGuard(body, this.localSpeechGuard, this.keepsSpeechLocal)
    ) {
      throw new ReinRequestError(clientProto("unsupported", "localSpeechGuardUnsupported"));
    }
    if (body.type === "server_browser" && !this.serverBrowserSupported) {
      throw new ReinRequestError(clientProto("unsupported", "serverBrowserUnsupported"));
    }
    if (body.type === "browser" && !this.browserAgentSupported) {
      throw new ReinRequestError(clientProto("unsupported", "browserAgentUnsupported"));
    }
    // Checked after the handshake, so a colour picked while a slow hello was
    // still on its way never reaches a daemon that cannot store it.
    if (body.type === "set_machine_appearance" && !this.machineAppearanceSupported) {
      throw new ReinRequestError(clientProto("unsupported", "machineAppearanceUnsupported"));
    }
    if (SECRETS_REQUESTS.has(body.type) && !this.secretsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "secretsUnsupported"));
    }
    // An older daemon cannot parse them; the editor falls back to `upsert`.
    if (isMcpEdit(body) && !this.mcpEditsSupported) {
      throw new ReinRequestError(clientProto("unsupported", "mcpEditsUnsupported"));
    }
    // Cancelling is only a hint: an older daemon cannot parse it and lets the
    // search run out, so there is nothing to send (ADR-209).
    if (body.type === "fs_search_cancel" && !this.fsSearchCancelSupported) {
      return { type: "ack" } as ResponseOf<T>;
    }
    // An action the daemon runs once per id carries the same id on every
    // copy (ADR-210). Only a copy sent that way may be sent again: one sent
    // bare to an older daemon could land twice.
    const actionId = sentOnce(body) && this.idempotentActionsSupported ? newActionId() : undefined;
    const resendable = () =>
      isIdempotent(body, this.lastHello) && (!sentOnce(body) || actionId !== undefined);
    // The drop that cut off a copy already written. Whatever goes wrong after
    // it (a reconnect that never finishes, a socket that closes again before
    // the resend is written) cannot say the action never arrived: the outcome
    // stays unknown and this error is what the caller gets.
    let written: ReinRequestError | null = null;
    // The run of the daemon that the cut-off copies went to.
    let writtenTo = "";
    for (;;) {
      if (options.pipelineAfterHello) {
        // It says who answers, also when it is sent again.
      } else if (madeFor === 0) madeFor = this.reachedComputer;
      else if (madeFor !== this.reachedComputer) throw written ?? this.notConnected();
      if (options.isForDaemon?.() === false) throw written ?? this.notConnected();
      const missing = unknownGuard(body, this.lastHello, madeWith);
      if (missing) {
        throw written ?? new ReinRequestError(clientProto("unsupported", missing.kind));
      }
      try {
        const wire =
          actionId === undefined
            ? body
            : ({ type: "once", action_id: actionId, request: body } as ClientRequest);
        const answer = (await this.dispatch(wire as typeof body, {
          timeoutMs: Math.max(1, deadline - Date.now()),
          allowedMs: timeoutMs,
          final: fixed || slack > 0,
          ...(!fixed && waitsForBulk(body.type) ? { bulkUntil: started + BULK_READ_LIMIT_MS } : {}),
        })) as ResponseOf<T>;
        const computer = this.computers[madeFor - 1];
        noteAccountAnswer(body, answer as unknown as ResponseBody, started, computer);
        return answer;
      } catch (error) {
        if (written && neverDispatched(error)) throw written;
        // A connection that drops again during the resend is the same
        // situation as the first drop: the daemon answers an idempotent
        // request once however many times it arrives, so it is asked again on
        // the next socket while the caller's deadline lasts.
        if (
          error instanceof ReinRequestError &&
          DISCONNECTED.has(error) &&
          resendable() &&
          deadline - Date.now() > 0
        ) {
          if (written === null) writtenTo = this.history;
          written ??= error;
          try {
            await this.untilHandshaken(Math.max(1, deadline - Date.now()));
          } catch {
            throw written;
          }
          // The resend goes to whatever daemon this new socket reached. Only
          // its own hello says whether it deduplicates; one that does not
          // (an older build after an update was rolled back) leaves the
          // outcome unknown instead of risking a second copy.
          if (!resendable()) throw written;
          // The copy may have landed before, so another one could run it twice. A daemon
          // that was started again forgot which actions it ran, and may stand on a
          // restored backup, without the ids of messages and starts.
          const isKnown =
            actionId === undefined ? this.goesOnFrom(writtenTo) : this.history === writtenTo;
          if (!isKnown && !isRepeatableRead(body)) throw written;
          continue;
        }
        throw error;
      }
    }
  }

  /**
   * Which computer this connection reached last, as its listeners know: a number that is
   * the same each time that computer answers ({@link isSameComputer}), and 0 before the
   * first hello. Work of more than one request passes it on to each.
   */
  get computer(): number {
    return this.knownComputer;
  }

  /**
   * Which run of the daemon answers, from the end of its handshake on. Who may ask anew
   * after a lost answer notes this as the first copy goes, and sends another only while
   * {@link goesOnFrom} says yes to it.
   */
  history = "";
  /** The runs that the last confirmed one goes on from, by {@link nameOf}. */
  private readonly goesOn = new Map<string, readonly string[]>();

  private nameOf(bootId: string | null): string {
    return `${bootId ?? ""}:${this.lostMark}`;
  }

  /** Whether the daemon can say that it goes on from an earlier run at all (ADR-325). */
  get tellsRuns(): boolean {
    return this.lastHello.resume_boot_ids === true;
  }

  /**
   * Whether the run that answers has what was sent to `run`, so an id it took is known: it
   * is that run, or it confirmed as it resumed that its journal holds everything up to
   * the cursor which that one issued (ADR-325). Another one may stand on a restored
   * backup. A backup from the cursor on, but before what was sent, is not told apart.
   */
  goesOnFrom(run: string | undefined): boolean {
    if (run === undefined) return false;
    return run === this.history || this.goesOn.get(this.history)?.includes(run) === true;
  }

  /** The number of the computer that said `hello`. */
  private numberOf(hello: Offers): number {
    const now: ReachedComputer = {
      machineId: hello.daemon_machine_id ?? null,
      journalId: hello.journal_id ?? null,
      hostId: hello.local_host ?? null,
    };
    // The one that was here goes first: an older daemon can look like several.
    const last = this.computers[this.reachedComputer - 1];
    const at =
      last && isSameComputer(last, now)
        ? this.reachedComputer - 1
        : this.computers.findIndex((each) => isSameComputer(each, now));
    const known = this.computers[at];
    if (!known) return this.computers.push(now);
    // A daemon that is signed out for now is still the machine it was.
    this.computers[at] = {
      machineId: now.machineId ?? known.machineId,
      journalId: now.journalId ?? known.journalId,
      hostId: now.hostId ?? known.hostId,
    };
    return at + 1;
  }

  /**
   * Whether this connection can take a request within `waitMs`: at once while
   * its session is up, after a reconnect that finishes in time, and `false`
   * for one that is offline, stopped or still reconnecting when the time is
   * up. A request on its own waits out its whole timeout instead; an action
   * sent to several computers asks this first, so one that is asleep or
   * re-dialing is named as not reached rather than holding the others' answer
   * (T3's "no longer wait on an unreachable environment").
   */
  reachableWithin(waitMs: number): Promise<boolean> {
    return this.untilHandshaken(waitMs).then(
      () => true,
      () => false,
    );
  }

  /**
   * This device's `clientMs` (by default now) on the daemon's clock, for
   * comparing with the times it stamps. The same time when the daemon did
   * not say its clock.
   */
  toDaemonClock(clientMs: number = Date.now()): number {
    return this.clock.toDaemon(clientMs);
  }

  /**
   * A live turn start is stamped by the daemon as it happens, so it says the
   * daemon's clock is at least there (a clock that caught up after its host
   * slept).
   */
  private observeDaemonTime(event: Event): void {
    if (event.type !== "turn_started") return;
    this.clock.observe(Date.parse(event.started_at), Date.now());
  }

  private notConnected(): ReinRequestError {
    return new ReinRequestError(clientProto("internal", "notConnected"));
  }

  /** Resolves once the handshake is done; waits through connect and reconnect. */
  private untilHandshaken(timeoutMs: number): Promise<void> {
    if (this.handshaken && this.socketOpen && this.transport) return Promise.resolve();
    const status = this.snapshot.status;
    const recovering = this.socketOpen || status === "connecting" || status === "degraded";
    if (this.stopped || this.fatal || !recovering) return Promise.reject(this.notConnected());
    return new Promise<void>((resolve, reject) => {
      const waiter = {
        resolve: () => {
          clearTimeout(waiter.timer);
          this.handshakeWaiters.delete(waiter);
          resolve();
        },
        reject: (error: ReinRequestError) => {
          clearTimeout(waiter.timer);
          this.handshakeWaiters.delete(waiter);
          reject(error);
        },
        timer: setTimeout(() => {
          waiter.reject(new ReinRequestError(clientProto("internal", "handshakeTimeout")));
        }, timeoutMs),
      };
      this.handshakeWaiters.add(waiter);
    });
  }

  private settleHandshakeWaiters(error: ReinRequestError | null): void {
    for (const waiter of [...this.handshakeWaiters]) {
      if (error) waiter.reject(error);
      else waiter.resolve();
    }
  }

  /**
   * Resolves as soon as `hello` (and any pipelined `subscribe`) has been
   * written to the current open socket, allowing safe read-only bootstrap RPCs
   * like `list_threads` to share the same RTT (ADR-178).
   */
  private untilHelloSent(timeoutMs: number): Promise<void> {
    if ((this.helloSent || this.handshaken) && this.socketOpen && this.transport) {
      return Promise.resolve();
    }
    const status = this.snapshot.status;
    const recovering = this.socketOpen || status === "connecting" || status === "degraded";
    if (this.stopped || this.fatal || !recovering) return Promise.reject(this.notConnected());
    return new Promise<void>((resolve, reject) => {
      const waiter = {
        resolve: () => {
          clearTimeout(waiter.timer);
          this.helloSentWaiters.delete(waiter);
          resolve();
        },
        reject: (error: ReinRequestError) => {
          clearTimeout(waiter.timer);
          this.helloSentWaiters.delete(waiter);
          reject(error);
        },
        timer: setTimeout(() => {
          waiter.reject(new ReinRequestError(clientProto("internal", "handshakeTimeout")));
        }, timeoutMs),
      };
      this.helloSentWaiters.add(waiter);
    });
  }

  private settleHelloSentWaiters(error: ReinRequestError | null): void {
    for (const waiter of [...this.helloSentWaiters]) {
      if (error) waiter.reject(error);
      else waiter.resolve();
    }
  }

  private async dispatch<T extends ClientRequest["type"]>(
    body: Extract<ClientRequest, { type: T }>,
    // `allowedMs` is all the time the caller gave, for the error to name: a
    // copy sent again after a drop has only what is left of it. `final` is a
    // deadline that cannot be extended again.
    options: { timeoutMs?: number; allowedMs?: number; final?: boolean; bulkUntil?: number } = {},
  ): Promise<ResponseOf<T>> {
    if (!this.socketOpen || !this.transport) {
      throw new ReinRequestError(clientProto("internal", "notConnected"));
    }

    const id = ++this.frameId;
    const frame: ClientFrame = { id, body };
    if (frame.body.type === "git_status" && this.workspaceUpdatesSupported) {
      frame.body = { ...frame.body, updates: true };
    }
    if (
      this.longPushSupported &&
      ((frame.body.type === "git_push" && (options.timeoutMs ?? 0) >= 31 * 60_000) ||
        (frame.body.type === "forge_open_pr" && (options.timeoutMs ?? 0) >= 35 * 60_000))
    ) {
      frame.body = { ...frame.body, long_push: true };
    }
    // The one for the count of unreadable threads closes no replay ({@link watchDamagedThreads}).
    if (body.type === "subscribe" && !("watch_damaged_threads" in body)) {
      // Remember the request so a late answer (after the request's own
      // timeout) can still close the replay at the boundary it names.
      const subscribe = body as Extract<ClientRequest, { type: "subscribe" }>;
      this.subscribeId = id;
      this.subscribeSince = subscribe.since_seq ?? null;
    }
    const timeoutMs = options.timeoutMs ?? this.options.requestTimeoutMs;
    const sentAt = Date.now();
    const pending: Pending = {
      id,
      body,
      resolve: () => undefined,
      reject: () => undefined,
      timer: setTimeout(() => undefined, 0),
    };
    clearTimeout(pending.timer);

    const promise = new Promise<ResponseBody>((resolve, reject) => {
      pending.resolve = resolve;
      pending.reject = reject;
      const expire = (slack: number) => {
        // A secure frame is delivered only after reassembly. Its fragments
        // have no request id, so only opt-in requests get this bounded grace.
        // An ordinary ping, presence or data for a sibling never extends it.
        if (options.bulkUntil !== undefined) {
          const ackAt = pending.uploadAckAt ?? Number.NEGATIVE_INFINITY;
          const progress = Math.max(this.bulkProgressAt(), ackAt);
          const now = Date.now();
          // Preserve the reply budget after a slow replay, charging at most
          // another two minutes for the time spent behind earlier chunks.
          const queued = Math.min(BULK_READ_LIMIT_MS, Math.max(0, ackAt - sentAt));
          const until = Math.min(options.bulkUntil + queued, progress + BULK_PROGRESS_MS);
          if (progress >= sentAt && progress <= now && until > now) {
            pending.timer = setTimeout(() => expire(until - sentAt - timeoutMs), until - now);
            return;
          }
        }
        this.pending.delete(id);
        reject(
          new ReinRequestError(
            clientProto("internal", "requestTimeout", {
              // A `once` copy is named by the action it carries (ADR-210).
              params: {
                request: onceRequestType(body),
                seconds: Math.round(((options.allowedMs ?? timeoutMs) + slack) / 1000),
              },
            }),
            id,
          ),
        );
      };
      // The link may turn out to be a poor one only while this waits: then
      // the answer gets the extra time once, now (ADR-293).
      pending.timer = setTimeout(() => {
        const slack = options.final ? 0 : (this.transport?.slackMs?.() ?? 0);
        if (slack > 0) pending.timer = setTimeout(() => expire(slack), slack);
        else expire(0);
      }, timeoutMs);
    });

    this.pending.set(id, pending);

    const finishRead = bulkRead(onceRequestType(body)) ? this.transport.expectBulk?.() : undefined;
    try {
      this.sendFrame(JSON.stringify(frame), id);
    } catch (error) {
      finishRead?.(false);
      clearTimeout(pending.timer);
      this.pending.delete(id);
      throw new ReinRequestError(
        error instanceof ReinRequestError
          ? error.proto
          : clientProto("internal", "sendFailed", {
              message: error instanceof Error ? error.message : undefined,
            }),
        id,
      );
    }

    let streaming = false;
    try {
      const result = await promise;
      streaming = result?.type === "blob" || result?.type === "fs_download";
      return result as ResponseOf<T>;
    } finally {
      finishRead?.(streaming);
    }
  }

  // ---------------------------------------------------------------------
  // Socket lifecycle
  // ---------------------------------------------------------------------

  private openSocket(): void {
    if (this.stopped || this.fatal) return;
    this.retryHeld = false;
    // A new socket is a new daemon connection: the old one's state is gone.
    this.endSession();

    this.socketOpen = false;
    this.helloSent = false;
    this.holdingSubscribeFinish = false;
    this.deferredSubscribeResult = null;
    this.holdingAvailable = false;
    this.heldAvailable = undefined;
    this.heldAppearance = undefined;
    this.transportDegraded = false;
    this.transportRtt = false;
    this.relayOnly = false;
    this.receivedChunk = null;
    this.attemptStartedAt = Date.now();
    if (this.snapshot.nextRetryAt != null) this.patchSnapshot({ nextRetryAt: null });
    this.socketSeq += 1;
    const seq = this.socketSeq;
    const current = () => seq === this.socketSeq && this.transport !== null;
    const handlers: TransportHandlers = {
      onOpen: () => {
        if (!current()) return;
        this.socketOpen = true;
        // Keep the delivered and acknowledged cursors across reconnects so
        // the subscribe replay resumes exactly where the previous socket
        // stopped.
        this.replaying = true;
        this.supersededReplayThrough = null;
        this.replayBuffer = [];
        this.heldWatermark = 0;
        void this.performHello();
      },
      onMessage: (data) => {
        if (current()) this.handleMessage(data);
      },
      onBinary: (data) => {
        if (current()) this.handleBinary(data);
      },
      onClose: (frame) => {
        if (current()) this.handleClose(frame.code, frame.reason, frame.error);
      },
      onTransportStatus: (status) => {
        if (current()) this.handleTransportStatus(status);
      },
      onSlept: () => {
        if (current()) this.wake({ redial: true, resume: true });
      },
      onError: (failure) => {
        if (!current()) return;
        // During resume the engine owns the redials, so a refused open
        // reports a path error without closing the session.
        if (
          failure.kind === "relayHostOffline" &&
          this.transportDegraded &&
          this.transport?.relayOnly
        ) {
          this.noteRelayRefusal();
          if (this.relayOffline) return;
        }
        this.errorSeq = seq;
        this.patchSnapshot({ error: clientProto("internal", failure.kind, failure) });
      },
    };

    try {
      this.transport = this.transportFactory({
        url: this.options.url,
        token: this.options.token ?? null,
        attempt: this.attempt,
      });
      this.transport.connect(handlers);
    } catch (error) {
      this.patchSnapshot({
        error: clientProto("internal", "transportCreate", {
          message: error instanceof Error ? error.message : undefined,
        }),
      });
      this.scheduleReconnect();
    }
  }

  /**
   * Asks for the count of unreadable threads and its changes. A hello has to offer it
   * first, and the subscribe went out with the hello, so this is a second one, after
   * the handshake and with nobody waiting for it. It names this client's own cursor: a
   * live-edge subscribe on a connection that already streams would let the daemon skip
   * an event it has not forwarded yet, and one sent twice is dropped by its sequence.
   */
  private watchDamagedThreads(): void {
    const topics = this.options.topics ?? ["all"];
    if (!this.damagedCountsSupported || !topics.some((it) => it === "all" || it === "threads"))
      return;
    // Without an answer the count comes with the next hello and list, as before.
    void this.request({
      type: "subscribe",
      topics,
      since_seq: Math.max(this.lastSeq, this.ackSeq),
      watch_damaged_threads: true,
    }).catch(() => undefined);
  }

  private async performHello(): Promise<void> {
    // The socket this hello runs on. It can close, or another hello can take
    // over, during any wait below; from then on this one changes nothing.
    const transport = this.transport;
    this.helloSeq += 1;
    const helloSeq = this.helloSeq;
    const live = () =>
      this.helloSeq === helloSeq && this.transport === transport && this.socketOpen;
    try {
      const helloSentAt = Date.now();
      const helloPromise = this.request(
        {
          type: "hello",
          protocol_version: 1,
          device: this.device,
        },
        { timeoutMs: 6_000 },
      );

      // Pipeline `subscribe` immediately behind `hello` even when a
      // `followedThreads` provider is registered or a non-zero cursor exists.
      // Hold `finishSubscribe` (`holdingSubscribeFinish = true`) until `hello`
      // verifies `journal_id` and `thread_watch` so a stale/changed journal can
      // never flush wrong-journal events to listeners (ADR-094, ADR-178).
      this.skippedReplay = false;
      this.subscribeAccepted = false;
      this.holdingSubscribeFinish = false;
      this.deferredSubscribeResult = null;
      let pipelinedSubscribe: {
        promise: Promise<ResponseOf<"subscribe">>;
        followedThreads: string[] | null;
        sinceSeq: number | null;
        seedJournalId: string | null;
        bootId: string | null;
      } | null = null;

      const existingCursor = Math.max(this.lastSeq, this.ackSeq);
      const settledSeed =
        existingCursor === 0 && this.cursorSeed !== null && this.cursorSeedState.settled
          ? this.cursorSeedState.value
          : null;
      const canPipelineSubscribe =
        existingCursor > 0 || this.cursorSeed === null || this.cursorSeedState.settled;

      if (canPipelineSubscribe && live()) {
        const sinceSeq =
          existingCursor > 0
            ? existingCursor
            : settledSeed && settledSeed.seq > 0
              ? settledSeed.seq
              : null;
        const seedJournalId =
          existingCursor === 0 && settledSeed && settledSeed.seq > 0 ? settledSeed.journalId : null;
        const followedThreads = this.followedThreads ? [...this.followedThreads()].sort() : null;
        this.holdingSubscribeFinish = true;
        const promise = this.request(
          {
            type: "subscribe",
            topics: this.options.topics ?? ["all"],
            since_seq: sinceSeq,
            accepts_snapshot: true,
            ...(followedThreads ? { thread_ids: followedThreads } : {}),
          },
          { timeoutMs: 6_000 },
        );
        // Prevent an unhandled rejection if `hello` fails first.
        void promise.catch(() => undefined);
        pipelinedSubscribe = {
          promise,
          followedThreads,
          sinceSeq,
          seedJournalId,
          bootId: existingCursor > 0 ? this.cursorBootId : (settledSeed?.bootId ?? null),
        };
      }

      if (live()) {
        this.helloSent = true;
        this.settleHelloSentWaiters(null);
        emit([...this.helloSentListeners], undefined);
      }

      const hello = await helloPromise;
      if (!live()) return;

      if (hello.type !== "hello") {
        throw new ReinRequestError(clientProto("internal", "helloUnexpected"));
      }
      // Read before anything else waits, so the window is the round trip.
      this.clock.record({
        daemonNowMs: hello.daemon_now ? Date.parse(hello.daemon_now) : undefined,
        requestedAtMs: helloSentAt,
        receivedAtMs: Date.now(),
      });
      this.lastHello = hello;
      // Pushes from here on belong to this hello's ready, until it is sent.
      this.holdingAvailable = true;
      this.heldAvailable = undefined;
      this.heldAppearance = undefined;
      this.heldDamaged = undefined;
      this.accountLimitsSupported = hello.account_limits ?? false;
      this.usagePricesSupported = hello.usage_prices ?? false;
      this.usageHiddenModelsSupported = hello.usage_hidden_models ?? false;
      this.memorySupported = hello.memory ?? false;
      this.instructionsSupported = hello.instructions ?? false;
      this.workflowsSupported = hello.workflows ?? false;
      this.usageModelMergesSupported = hello.usage_model_merges ?? false;
      this.threadSearchSupported = hello.thread_search ?? false;
      this.clientMessageIdsSupported = hello.client_message_ids ?? false;
      this.connectSignInSupported = hello.connect_sign_in ?? false;
      this.threadWatchSupported = hello.thread_watch ?? false;
      this.threadExtrasSupported = hello.thread_extras ?? false;
      this.projectConfigSupported = hello.project_config ?? false;
      this.projectFoldersSupported = hello.project_folders ?? false;
      this.subagentLaunchSupported = hello.subagent_launch ?? false;
      this.promptEnhancementSupported = hello.prompt_enhancement ?? false;
      this.voiceWordsSupported = hello.voice_words ?? false;
      this.localServersSupported = hello.local_servers ?? false;
      this.homeWidgetsSupported = hello.home_widgets ?? false;
      this.localSpeechSupported = hello.local_speech ?? false;
      this.localSpeechPartials = hello.local_speech_partials ?? false;
      this.localSpeechGuard = hello.local_speech_guard ?? false;
      this.speechEpochs = hello.speech_epochs === true && hello.speech_destinations === true;
      this.browserAgentSupported = hello.browser_agent ?? false;
      this.serverBrowserSupported = hello.server_browser ?? false;
      this.appAppearanceSupported = hello.app_appearance ?? false;
      // A new session (perhaps a restarted daemon, whose numbering starts
      // again) is read afresh.
      if (this.devicesSwitchesNow) {
        this.devicesSwitchesNow = null;
        emit([...this.devicesSwitchesListeners], null);
      }
      this.noteDevicesEnabled(hello.devices ?? null);
      this.hostLoadNow = hello.host_load ?? null;
      this.machineAppearanceSupported = hello.machine_appearance ?? false;
      this.secretsSupported = hello.secrets ?? false;
      this.fsSearchCancelSupported = hello.fs_search_cancel ?? false;
      this.fsFindFilesSupported = hello.fs_find_files ?? false;
      this.searchDetailsSupported = hello.search_details ?? false;
      this.fsDownloadSupported = hello.fs_download ?? false;
      this.prActionsSupported = hello.pr_actions ?? false;
      this.journalSpaceSupported = hello.journal_space ?? false;
      this.scheduleFiltersSupported = hello.schedule_filters ?? false;
      this.restartQuestionsSupported = hello.restart_questions ?? false;
      this.queueRevisionsSupported = hello.queue_message_revisions ?? false;
      this.sideChatStartIdsSupported = hello.side_chat_start_ids ?? false;
      this.damagedCountsSupported =
        (hello.thread_recovery ?? false) && (hello.thread_recovery_counts ?? false);
      this.scheduleRevisionSupported = hello.schedule_revision ?? false;
      this.projectOverrideFieldsSupported = hello.project_override_fields ?? false;
      this.issueCreateExpectationsSupported = hello.issue_create_expectations ?? false;
      this.pingSupported = hello.ping ?? false;
      this.mcpEditsSupported = hello.mcp_edits ?? false;
      this.threadTailSupported = hello.thread_tail ?? false;
      this.terminalPaste = hello.terminal_paste ?? false;
      this.terminalPasteAck = hello.terminal_paste_ack ?? false;
      this.workspaceUpdatesSupported = hello.workspace_updates ?? false;
      this.diffEtagsSupported = hello.diff_etags ?? false;
      this.longPushSupported = hello.long_push ?? false;
      this.idempotentActionsSupported = hello.idempotent_actions ?? false;
      this.daemonBootIdNow = hello.daemon_boot_id ?? null;
      // An older one names neither its run nor its journal: it can be another each time.
      if (!hello.daemon_boot_id && !hello.journal_id) this.lostMark = newActionId();

      this.everReady = true;
      // Sequence numbers only mean something inside one journal. A daemon
      // whose journal changed (a wiped or replaced data directory) starts
      // over, so this client's cursors are dropped instead of resumed past
      // the new head (ADR-094).
      const journalId = hello.journal_id ?? null;
      let journalChanged = false;
      if (journalId !== null && this.journalId !== null && journalId !== this.journalId) {
        this.lastSeq = 0;
        this.ackSeq = 0;
        this.cursorBootId = null;
        journalChanged = true;
        this.snapshotPending = true;
      }
      if (journalId !== null) this.journalId = journalId;
      // The cursor the daemon accepted and replayed from on this socket; null
      // for a live-edge start, a refused or timed-out subscribe, or a skip.
      let resumedFrom: number | null = null;
      let followedThreads: string[] | null = null;
      this.relayOffline = false;
      this.firstRelayRefusalAt = null;
      // Lists pipelined behind the hello can arrive before the subscribe ends,
      // and count as read on this connection.
      const connectedAt = Date.now();
      this.stopLiveness();

      // Check whether the pipelined subscribe's journal and `thread_watch`
      // filter still match what `hello` reported.
      const desiredFollowed =
        this.threadWatchSupported && this.followedThreads
          ? [...this.followedThreads()].sort()
          : null;
      const seedJournalMatches =
        pipelinedSubscribe === null ||
        pipelinedSubscribe.seedJournalId === null ||
        (journalId !== null && pipelinedSubscribe.seedJournalId === journalId);
      // The daemon was started again since the cursor was issued, perhaps on a
      // restored backup whose journal grew past it with other turns. Only the daemon
      // can tell, from the run the cursor names (ADR-325), and whether it reads that
      // is said by its hello, so the subscribe sent with the hello could not ask. It
      // is asked again; a restart that kept its history still replays only the gap.
      const cursorNeedsBoot = (bootId: string | null) =>
        hello.resume_boot_ids === true && bootId !== null && bootId !== this.daemonBootIdNow;
      const pipelinedMatches =
        pipelinedSubscribe !== null &&
        !journalChanged &&
        seedJournalMatches &&
        !(pipelinedSubscribe.sinceSeq !== null && cursorNeedsBoot(pipelinedSubscribe.bootId)) &&
        JSON.stringify(pipelinedSubscribe.followedThreads) === JSON.stringify(desiredFollowed);

      // Events have no subscription id. Keep the old replay quarantined
      // until its ordered answer arrives, even if Hello finished first.
      // Without that boundary a live-edge subscribe could promote history
      // (including old approval requests) to live notifications.
      if (pipelinedSubscribe && !pipelinedMatches) {
        const superseded = await pipelinedSubscribe.promise.catch(() => null);
        if (!live()) return;
        if (this.subscribeId !== null) {
          this.abandonTransport(transport, 1000, "superseded subscribe timed out");
          return;
        }
        // A live-edge subscribe sends no history. A resume can release live
        // events before its reply, so discard only the replay it identifies.
        // Without a boundary we cannot safely promote any of it to news.
        if (pipelinedSubscribe.sinceSeq !== null) {
          const through = superseded?.type === "subscribed" ? superseded.replay_through : null;
          this.replayBuffer =
            through == null ? [] : this.replayBuffer.filter(({ seq }) => seq > through);
          // The forwarder keeps sending after this reply. A replacement
          // replay can include those live events too.
          this.supersededReplayThrough = through ?? null;
        } else {
          this.supersededReplayThrough = 0;
        }
      }

      try {
        // On the first connection nothing was delivered, so start at the live
        // edge; after a reconnect ask for the gap and let the daemon replay it
        // before going live (ADR-003). The answer names the journal head it
        // served, which is the only honest replay boundary: a live event can
        // arrive before this answer and must not be mistaken for history.
        let resumeFrom = Math.max(this.lastSeq, this.ackSeq);
        const seed = this.cursorSeed;

        this.holdingSubscribeFinish = false;
        let answer: ResponseOf<"subscribe">;
        if (pipelinedSubscribe && pipelinedMatches) {
          this.cursorSeed = null;
          if (
            pipelinedSubscribe.seedJournalId !== null &&
            pipelinedSubscribe.sinceSeq !== null &&
            pipelinedSubscribe.sinceSeq > 0
          ) {
            this.lastSeq = pipelinedSubscribe.sinceSeq;
            this.ackSeq = pipelinedSubscribe.sinceSeq;
            // Until this run has answered, the cursor is the one's that issued it.
            this.cursorBootId = pipelinedSubscribe.bootId;
            resumeFrom = pipelinedSubscribe.sinceSeq;
          } else {
            resumeFrom = pipelinedSubscribe.sinceSeq ?? 0;
          }
          followedThreads = pipelinedSubscribe.followedThreads;
          const deferred = this.deferredSubscribeResult;
          this.deferredSubscribeResult = null;
          if (deferred !== null) {
            this.applySubscribeResult(deferred);
          }
          answer = await pipelinedSubscribe.promise;
        } else {
          this.deferredSubscribeResult = null;
          // A first connect may resume from a cursor an earlier run saved with
          // its threads, so only the gap since then is sent (ADR-094). It is
          // used once, and only on the journal it was saved from. A socket
          // lost during the wait leaves it for the next attempt.
          if (resumeFrom === 0 && seed !== null && journalId !== null) {
            const saved = await withDeadline(seed, CURSOR_SEED_WAIT_MS);
            if (!live()) return;
            if (saved && saved.journalId === journalId && saved.seq > 0) {
              this.lastSeq = saved.seq;
              this.ackSeq = saved.seq;
              this.cursorBootId = saved.bootId ?? null;
              resumeFrom = saved.seq;
            }
          }
          this.cursorSeed = null;
          // The set goes with the subscribe, so the replay of the gap is
          // filtered like the live stream (ADR-114); the daemon applies it
          // before replaying, whatever happens to the answer.
          followedThreads = desiredFollowed;
          answer = await this.request(
            {
              type: "subscribe",
              topics: this.options.topics ?? ["all"],
              since_seq: resumeFrom > 0 ? resumeFrom : null,
              ...(resumeFrom > 0 && hello.resume_boot_ids && this.cursorBootId !== null
                ? { since_boot_id: this.cursorBootId }
                : {}),
              accepts_snapshot: true,
              ...(followedThreads ? { thread_ids: followedThreads } : {}),
            },
            { timeoutMs: 6_000 },
          );
        }
        // The answer was already read as it arrived (`handleMessage`): a skip
        // or a reset set `snapshotPending`. Only a resume the daemon accepted
        // at or past the cursor confirms it.
        if (
          answer.type === "subscribed" &&
          !this.snapshotPending &&
          resumeFrom > 0 &&
          (answer.replay_through ?? 0) >= resumeFrom
        ) {
          resumedFrom = resumeFrom;
        }
      } catch {
        // The request timed out, but its answer may still arrive. Keep the
        // held frames buffered: `handleMessage` flushes them with the answer's
        // boundary, and a dropped socket discards them so the next subscribe
        // replays the same range. Reads and lists still work meanwhile.
        // A late answer can say the daemon skipped the gap after ready has
        // already fired. Rebuild now if this resume is still unconfirmed.
        if (live() && this.subscribeSince !== null) {
          this.snapshotPending = true;
          // Nor did one whose run says nothing confirm that it goes on from there.
          if (this.daemonBootIdNow === null) this.lostMark = newActionId();
        }
      }
      // The subscribe also ends when its socket closes. Then there is no
      // session: waiting requests stay for the next socket's handshake.
      if (!live()) return;
      this.handshaken = true;
      this.history = this.nameOf(this.daemonBootIdNow);
      this.reachedComputer = this.numberOf(hello);
      this.lastInboundAt = Date.now();
      // Only now is the link back: a daemon that answers hello and drops during
      // the subscribe must keep its backoff and the time the outage began.
      this.attemptBeforeOnline = this.attempt;
      this.onlineAt = Date.now();
      this.attempt = 0;
      if (this.transportDegraded) {
        // Its paths went down meanwhile; `handleTransportStatus` says when
        // one returns.
        this.setSnapshot({
          status: "degraded",
          attempt: 0,
          lastConnectedAt: connectedAt,
          latencyMs: null,
          downSince: this.snapshot.downSince ?? Date.now(),
          nextRetryAt: null,
        });
      } else {
        this.setSnapshot({
          status: "online",
          attempt: 0,
          lastConnectedAt: connectedAt,
          error: null,
          downSince: null,
          nextRetryAt: null,
          lastClose: null,
          transportDetail: null,
        });
      }
      // A status listener may have stopped or restarted the client.
      if (!live()) return;
      this.sessionLive = true;
      this.settleHandshakeWaiters(null);
      this.scheduleLiveness();

      const snapshotPending = this.snapshotPending;
      this.snapshotPending = false;
      const historyReplaced = this.historyReplaced;
      this.historyReplaced = false;
      const reconnected = this.readySent;
      this.readySent = true;
      const ready: ReadyInfo = {
        reconnected,
        hosts: hello.hosts,
        localHostId: hello.local_host,
        daemonTimezone: hello.daemon_timezone ?? "",
        // A daemon older than ADR-056 omits it and speaks the three tabs.
        threadLifecycle: hello.thread_lifecycle ?? 1,
        continueAfterRestart: hello.continue_after_restart ?? null,
        threadGroups: hello.thread_groups ?? null,
        ungroupMembers: hello.ungroup_members ?? false,
        threadMoves: hello.thread_moves ?? null,
        damagedThreads: hello.thread_recovery
          ? (this.heldDamaged ?? hello.damaged_thread_count ?? 0)
          : null,
        // Unknown until the daemon measured two days, and from an older one.
        alwaysOn: hello.always_on ?? null,
        computerName: hello.computer_name ?? null,
        managedPolicy: hello.managed_policy ?? null,
        serverVersion: hello.server_version,
        selfUpdate: withAvailableVersion(hello.self_update ?? null, this.heldAvailable),
        // A push that came after the hello is newer than it.
        hostLoad: this.hostLoadNow,
        deviceId: hello.device_id,
        // A daemon older than this field answers without it, and a signed-out
        // daemon has no machine to name.
        daemonMachineId: hello.daemon_machine_id ?? null,
        journalId,
        snapshotRequired: snapshotPending,
        ...(snapshotPending && historyReplaced ? { historyReplaced } : {}),
        resumedFrom: snapshotPending ? null : resumedFrom,
        followedThreads,
        daemonBootId: hello.daemon_boot_id ?? null,
        // An older daemon keeps no colour, and cannot be given one.
        machineAppearance: hello.machine_appearance ?? false,
        appearance: this.heldAppearance ?? hello.appearance ?? { color: null },
      };
      this.holdingAvailable = false;
      this.heldAvailable = undefined;
      this.heldAppearance = undefined;
      this.heldDamaged = undefined;
      this.knownComputer = this.reachedComputer;
      this.knownHello = hello;
      emit([...this.readyListeners], ready);
      // One still unanswered closes its own replay first (`applySubscribeResult`).
      if (live() && this.subscribeAccepted) this.watchDamagedThreads();
    } catch (error) {
      const proto = error instanceof ReinRequestError ? error.proto : null;
      // The daemon's refusal still counts when the socket closed right behind
      // it, but not once the client stopped or a newer attempt took over.
      const latest =
        this.helloSeq === helloSeq &&
        !this.stopped &&
        (this.transport === transport || this.transport === null);
      // A refused credential or a daemon that does not speak this protocol
      // will refuse again: wait for the person instead of retrying.
      if (
        latest &&
        (proto?.code === "unauthorized" ||
          proto?.code === "forbidden" ||
          (proto?.code === "unsupported" && !clientSource(proto)))
      ) {
        this.fatal = true;
        this.clearReconnect();
        this.settleHandshakeWaiters(new ReinRequestError(proto));
        // Through the close path, so the next Retry opens a new socket
        // instead of saying hello again on this closed one.
        this.abandonTransport(transport, 1000, proto.message);
        this.setSnapshot({ status: "offline", error: proto, nextRetryAt: null });
        return;
      }
      // An older hello must not overwrite what a newer one reports, and a
      // socket that already closed has said why.
      if (!live()) return;
      this.holdingAvailable = false;
      this.heldAvailable = undefined;
      this.heldAppearance = undefined;
      this.holdingSubscribeFinish = false;
      this.deferredSubscribeResult = null;
      this.errorSeq = this.socketSeq;
      this.patchSnapshot({
        error: proto ?? clientProto("internal", "helloFailed"),
      });
      // A hello that timed out or failed leaves a socket nobody can use:
      // close it the way a drop would, which schedules the reconnect.
      this.abandonTransport(transport, 1000, "hello failed");
    }
  }

  /** Surfaces the active secure path (and its RTT) in the status bar. */
  private handleTransportStatus(status: TransportStatus): void {
    const active = status.active;
    this.transportRtt = active?.rtt_ms != null;
    if (this.transportRtt) this.latencyAt = Date.now();
    this.patchSnapshot({
      transport: active?.kind ?? "encrypted",
      latencyMs: active?.rtt_ms == null ? null : Math.round(active.rtt_ms),
    });
    // A transport that keeps its session while every path is down reports
    // `degraded` (ADR-091): the link is down even though the socket is not
    // closed, so say so, and come back online when a path returns.
    const degraded = status.state === "degraded";
    if (degraded && this.relayOffline && this.transport?.relayOnly) {
      this.parkDegradedRelay();
      return;
    }
    // Why the transport is degraded (e.g. `relay_restarting`, ADR-091), for
    // the status model; it can change while the state stays degraded.
    const detail = degraded ? (status.detail ?? null) : null;
    // Before the handshake ends there is no session to call degraded or online:
    // remember the path's state, and `performHello` publishes it with the rest.
    if (degraded === this.transportDegraded || !this.handshaken) {
      this.transportDegraded = degraded;
      this.patchSnapshot({ transportDetail: detail });
      return;
    }
    this.transportDegraded = degraded;
    if (degraded) {
      this.stopLiveness();
      this.setSnapshot({
        status: "degraded",
        latencyMs: null,
        downSince: this.snapshot.downSince ?? Date.now(),
        nextRetryAt: null,
        transportDetail: detail,
      });
    } else if (status.state === "online") {
      this.firstRelayRefusalAt = null;
      this.lastInboundAt = Date.now();
      this.setSnapshot({
        status: "online",
        error: null,
        downSince: null,
        lastClose: null,
        transportDetail: null,
      });
      this.scheduleLiveness();
    } else {
      this.patchSnapshot({ transportDetail: null });
    }
  }

  private handleBinary(data: ArrayBuffer): void {
    // PTY chunks and blob chunks can arrive thousands of times a second; they
    // never change connection state, so only touch the activity timestamp.
    this.busySince = null;
    this.lastInboundAt = Date.now();
    emit(this.binaryListeners, data);
  }

  /**
   * Joins a frame the daemon split for the paired transport.
   *
   * A frame over one transport frame arrives as `chunk` envelopes; they carry
   * the exact text of the original frame, so joining them loses nothing. Any
   * other frame returns false and is parsed normally.
   */
  private receiveChunk(data: string): boolean {
    if (!data.includes('"chunk"')) return false;
    let frame: { kind?: unknown; index?: unknown; last?: unknown; data?: unknown };
    try {
      frame = JSON.parse(data) as typeof frame;
    } catch {
      return false;
    }
    if (
      frame.kind !== "chunk" ||
      typeof frame.index !== "number" ||
      typeof frame.last !== "boolean" ||
      typeof frame.data !== "string"
    ) {
      return false;
    }
    if (frame.index === 0) {
      this.receivedChunk = { index: 0, text: frame.data, at: Date.now() };
    } else if (this.receivedChunk === null || frame.index !== this.receivedChunk.index + 1) {
      this.receivedChunk = null;
      this.patchSnapshot({
        error: clientProto("internal", "chunkOrder"),
      });
      return true;
    } else {
      this.receivedChunk.index = frame.index;
      this.receivedChunk.text += frame.data;
      this.receivedChunk.at = Date.now();
    }
    if (frame.last && this.receivedChunk !== null) {
      const joined = this.receivedChunk.text;
      this.receivedChunk = null;
      this.handleMessage(joined);
    }
    return true;
  }

  private handleMessage(data: string): void {
    this.busySince = null;
    this.lastInboundAt = Date.now();
    if (this.receiveChunk(data)) return;

    let frame: ServerFrame;
    try {
      frame = JSON.parse(data) as ServerFrame;
    } catch {
      this.patchSnapshot({
        error: clientProto("internal", "notJson"),
      });
      return;
    }

    if (frame.kind === "response") {
      // The subscribe answer closes the replay even when its request already
      // timed out: the timeout only stops the handshake from waiting, it does
      // not make the held frames older or newer than they are.
      if (frame.id === this.subscribeId) {
        this.subscribeId = null;
        if (this.holdingSubscribeFinish) {
          this.deferredSubscribeResult = frame.result;
        } else {
          this.applySubscribeResult(frame.result);
        }
      }
      const pending = this.pending.get(frame.id);
      if (!pending) return;
      clearTimeout(pending.timer);
      this.pending.delete(frame.id);
      if ("Ok" in frame.result) {
        // Bind the reply before resolving. The socket can close before an
        // awaiting reader installs its session-end listener.
        if (frame.result.Ok?.type === "blob" || frame.result.Ok?.type === "fs_download") {
          this.downloadReplies.add(frame.result.Ok);
        }
        pending.resolve(frame.result.Ok);
      } else {
        pending.reject(new ReinRequestError(frame.result.Err, frame.id));
      }
      return;
    }

    if (frame.kind === "terminal_event") {
      emit(this.terminalListeners, frame.event);
      return;
    }

    // Usage ticks and proxy changes are ephemeral by design: they have no
    // sequence number, so they never advance `lastSeq` or enter the replay.
    // Each of these frames names this client as its source, so a computer
    // kept in the background never feeds the front's stores (ADR-115).
    if (frame.kind === "usage_event") {
      emitUsageFrame(this, frame.event);
      return;
    }

    if (frame.kind === "proxy_event") {
      emitProxyFrame(this, frame.event);
      return;
    }

    if (frame.kind === "account_limits_changed") {
      emitAccountLimitsFrame(this, frame.report);
      return;
    }

    // Harness update output is a live stream of the running command; a
    // reconnecting view re-reads the versions instead of replaying it.
    if (frame.kind === "harness_event") {
      emit(this.harnessListeners, frame.event);
      emitHarnessFrame(this, frame.event);
      return;
    }

    // A harness install or sign-in moved on (ADR-116); a reconnecting view
    // re-reads the setup state instead of replaying these.
    if (frame.kind === "harness_setup_event") {
      emit(this.harnessSetupListeners, frame.event);
      emitHarnessSetupFrame(this, frame.event);
      return;
    }

    // An update of this machine moved on (ADR-095); not replayed.
    if (frame.kind === "host_update_event") {
      emit(this.hostUpdateListeners, frame.event);
      return;
    }

    // The release this machine offers changed after its hello (ADR-138); a
    // reconnect's hello says it again, so nothing is replayed.
    if (frame.kind === "host_update_available") {
      // The ready on its way says it, with whatever the hello said before.
      if (this.holdingAvailable) {
        this.heldAvailable = { version: frame.available_version };
        return;
      }
      emit(this.availableListeners, frame.available_version);
      return;
    }

    if (frame.kind === "folder_badges" || frame.kind === "git_status_changed") {
      if (this.workspaceUpdatesSupported) deliverWorkspaceUpdate(this, frame);
      return;
    }

    // The machine's load warnings changed (ADR-140); a reconnect's hello
    // says them again, so nothing is replayed.
    if (frame.kind === "host_load_changed") {
      this.hostLoadNow = frame.load;
      emit(this.hostLoadListeners, frame.load);
      return;
    }

    // Labs → Devices was turned on or off on this computer, and a device
    // screen this client watched ended (ADR-153); neither is replayed.
    if (frame.kind === "devices_enabled") {
      this.noteDevicesSwitches({
        enabled: frame.enabled,
        agent_tools: frame.agent_tools,
        revision: frame.revision,
      });
      return;
    }
    if (frame.kind === "device_stream_ended") {
      emit([...this.deviceStreamEndListeners], { streamId: frame.stream_id, reason: frame.reason });
      return;
    }
    if (frame.kind === "device_panel") {
      emit([...this.devicePanelListeners], {
        threadId: frame.thread_id,
        deviceId: frame.device_id,
        open: frame.open,
      });
      return;
    }

    // Thread groups was turned on or off on this machine (ADR-145); a
    // reconnect's hello says it again, so nothing is replayed.
    if (frame.kind === "thread_groups_changed") {
      emit(this.threadGroupsListeners, frame.enabled);
      return;
    }
    if (frame.kind === "thread_moves_changed") {
      emit(this.threadMovesListeners, frame.enabled);
      return;
    }

    if (frame.kind === "damaged_thread_count_changed") {
      if (this.holdingAvailable) this.heldDamaged = frame.count;
      else emit([...this.damagedThreadsListeners], frame.count);
      return;
    }

    // This computer's colour changed after its hello (ADR-150); a
    // reconnect's hello says it again, so nothing is replayed.
    if (frame.kind === "machine_appearance") {
      if (this.holdingAvailable) {
        this.heldAppearance = frame.appearance;
        return;
      }
      emit(this.appearanceListeners, frame.appearance);
      return;
    }

    if (frame.kind === "home_widgets_changed") {
      emit([...this.homeWidgetsListeners], frame.view);
      return;
    }

    // A harness's model list changed. A reconnecting view re-reads every
    // list instead of replaying these.
    if (frame.kind === "harness_models_event") {
      emitHarnessModelsFrame(this, frame.catalog);
      return;
    }

    // A scheduled task changed after a run, an edit or a rotation. A
    // reconnecting view re-reads the list instead of replaying this.
    if (frame.kind === "schedule_event") {
      emitScheduleFrame(this, frame.event);
      return;
    }

    // An import run's progress; a reconnecting client asks the daemon for the
    // current run instead of replaying this.
    if (frame.kind === "import_event") {
      emitImportFrame(this, frame.event);
      return;
    }

    // A background clone's progress; a reconnecting client lists the clones
    // instead of replaying this.
    if (frame.kind === "project_clone_event") {
      emitProjectCloneFrame(this, frame.event);
      return;
    }

    // A rein.json action's run; a reconnecting client lists the runs instead
    // of replaying this.
    if (frame.kind === "project_action_event") {
      emitProjectActionFrame(this, frame.event);
      return;
    }
    // Dev servers of the thread this client watches, and its tunnels'
    // closes (ADR-158); neither is replayed.
    if (frame.kind === "local_servers_changed") {
      emitLocalServersFrame(this, frame.view);
      return;
    }
    // An agent's browser call, for this app's hosted tabs (ADR-148).
    if (frame.kind === "browser_call") {
      const call: BrowserCall = { callId: frame.call_id, threadId: frame.thread_id, op: frame.op };
      emit([...this.browserCallListeners], call);
      return;
    }
    // An agent reads or changes this app's theme and sidebar.
    if (frame.kind === "app_appearance_call") {
      emit([...this.appAppearanceListeners], { callId: frame.call_id, op: frame.op });
      return;
    }
    // The computer's own browser (ADR-283): only that it changed, and the end
    // of a watch. Neither is replayed; a view reads it on every connection.
    if (frame.kind === "server_browser_changed") {
      emit([...this.serverBrowserListeners], undefined);
      return;
    }
    if (frame.kind === "server_browser_stream_ended") {
      emit([...this.serverBrowserEndListeners], {
        streamId: frame.stream_id,
        reason: frame.reason,
      });
      return;
    }
    if (frame.kind === "browser_agent_changed") {
      emit([...this.browserAgentListeners], frame.settings);
      return;
    }
    if (frame.kind === "tunnel_closed") {
      emit([...this.tunnelClosedListeners], { streamId: frame.stream_id, reason: frame.reason });
      return;
    }

    // The daemon left out transcript detail of threads this client does not
    // follow; the cursor moves past it so a resume does not ask for it
    // (ADR-114). Held during a replay: moving `lastSeq` then would drop the
    // replayed frames below it.
    if (frame.kind === "watermark") {
      if (this.replaying) this.heldWatermark = Math.max(this.heldWatermark, frame.seq);
      else this.lastSeq = Math.max(this.lastSeq, frame.seq);
      return;
    }

    if (frame.kind === "event") {
      if (isTransientEvent(frame.event)) {
        // These reuse the current watermark; deliver them live without moving
        // `lastSeq`, also during a replay: a drop would lose a held one for
        // good. A replayed `subagent_spawned` can then land on a newer state,
        // so the subagent store reads its lists again after every handshake.
        emit(this.eventListeners, { seq: frame.seq, event: frame.event });
        return;
      }
      if (this.replaying) {
        // Until hello confirms the journal, lastSeq may belong to the old
        // one. flushReplay deduplicates the held frames in sequence order.
        this.replayBuffer.push({ seq: frame.seq, event: frame.event });
        return;
      }
      if (frame.seq <= this.lastSeq) return;
      this.lastSeq = frame.seq;
      this.observeDaemonTime(frame.event);
      emit(this.eventListeners, { seq: frame.seq, event: frame.event });
    }
  }

  /**
   * Delivers the events held while the subscribe was open.
   *
   * `replayThrough` is the final head to acknowledge. The first accepted
   * subscribe determines where history ends, even when changing the followed
   * threads required a second subscribe. Without a boundary a resume's held
   * frames are history.
   *
   * `firstConnect` says the subscribe asked from the live edge
   * (`since_seq: null`). Nothing was replayed in that case, whatever boundary
   * the answer names: the daemon sends no history for a live-edge subscribe,
   * so every held frame reached this socket after it opened and is news. A
   * frame that arrived between `hello` and `subscribe` belongs here too, even
   * though the daemon's journal head (and therefore `replayThrough`) already
   * covers its sequence.
   */
  private flushReplay(replayThrough: number | null, firstConnect = false): void {
    if (!this.replaying) return;
    this.replaying = false;
    const historyThrough = this.supersededReplayThrough ?? replayThrough;
    // A snapshot already advanced lastSeq to its head. Within the skipped
    // gap only deliver notifications known to be live, once each. Leave
    // transcript detail to the complete reload (ADR-094).
    let deliveredThrough = this.skippedReplay
      ? (this.supersededReplayThrough ?? this.lastSeq)
      : this.lastSeq;
    const pending = this.replayBuffer.splice(0).sort((left, right) => left.seq - right.seq);
    for (const envelope of pending) {
      if (envelope.seq <= deliveredThrough) continue;
      deliveredThrough = envelope.seq;
      if (envelope.seq <= this.lastSeq && !isNotificationEvent(envelope.event)) continue;
      this.lastSeq = Math.max(this.lastSeq, envelope.seq);
      const isReplay = !firstConnect && (historyThrough === null || envelope.seq <= historyThrough);
      if (!isReplay) this.observeDaemonTime(envelope.event);
      const replayed: EventEnvelope = {
        seq: envelope.seq,
        event: envelope.event,
        ...(isReplay ? { replayed: true } : {}),
      };
      emit(this.eventListeners, replayed);
    }
    // The acknowledged boundary covers the replay (or the live edge) the
    // daemon served, so a later reconnect asks from the right place. It is
    // kept apart from `lastSeq`: the reply may name a head that covers frames
    // still queued for this socket, and those are delivered, not dropped.
    if (replayThrough !== null) {
      this.ackSeq = Math.max(this.ackSeq, replayThrough);
    }
    this.lastSeq = Math.max(this.lastSeq, this.heldWatermark);
    this.heldWatermark = 0;
  }

  /** Closes the replay window with the subscribe answer's boundary. */
  private finishSubscribe(replayThrough: number | null, accepted: boolean): void {
    // A subscribe from the live edge replayed nothing, however its answer
    // names the boundary: the daemon sends no history for `since_seq: null`, so
    // every held frame is live. A resumed subscribe's held frames are history
    // unless the boundary says otherwise. A refused subscribe gets no such
    // benefit of the doubt.
    const firstConnect = accepted && this.subscribeSince === null;
    this.subscribeSince = null;
    this.flushReplay(replayThrough, firstConnect);
  }

  private applySubscribeResult(result: Extract<ServerFrame, { kind: "response" }>["result"]): void {
    if ("Ok" in result) {
      const answer = result.Ok;
      const issuedBy = this.cursorBootId;
      if (answer.type === "subscribed" || answer.type === "ack") {
        // From here on the cursors move with what this run of the daemon sends.
        this.cursorBootId = this.daemonBootIdNow;
        this.subscribeAccepted = true;
      }
      if (answer.type === "subscribed") {
        const head = answer.replay_through ?? 0;
        // A head below the cursor asked from means this journal never
        // issued that cursor: it was wiped or replaced. An older daemon
        // says so only this way (it answers its own head); a newer one
        // also sets `snapshot_required` for a client that can reload.
        const behind = this.subscribeSince !== null && head < this.subscribeSince;
        if (answer.snapshot_required || behind) {
          // No history was sent. The reload covers the gap through this
          // head. flushReplay preserves notifications from the live stream
          // that a superseded subscribe already opened.
          this.lastSeq = head;
          this.ackSeq = head;
          this.subscribeSince = null;
          this.skippedReplay = true;
          this.snapshotPending = true;
          if (behind) {
            this.historyReplaced = true;
            this.lostMark = newActionId();
            if (this.handshaken) this.history = this.nameOf(this.daemonBootIdNow);
          }
        } else if (
          this.subscribeSince !== null &&
          issuedBy !== null &&
          issuedBy !== this.daemonBootIdNow &&
          // Only such a daemon looks up which run issued the cursor.
          this.lastHello.resume_boot_ids === true &&
          // What waited for a later answer was given up already.
          !this.handshaken
        ) {
          const before = this.nameOf(issuedBy);
          const runs = [before, ...(this.goesOn.get(before) ?? [])].slice(0, EARLIER_RUNS);
          this.goesOn.clear();
          this.goesOn.set(this.nameOf(this.daemonBootIdNow), runs);
        }
        this.finishSubscribe(answer.replay_through ?? null, true);
        // It came after the handshake stopped waiting for it.
        if (this.sessionLive) this.watchDamagedThreads();
      } else if (answer.type === "ack") {
        // An older daemon acknowledges the subscribe without naming a
        // boundary. A live-edge subscribe (`since_seq: null`) replayed
        // nothing, so the held frames are news; a resumed one is history.
        this.finishSubscribe(null, true);
      } else {
        // Any other successful answer is not a subscribe acceptance.
        this.finishSubscribe(null, false);
      }
    } else {
      // A refused subscribe has no boundary. Held frames cannot be the
      // gap replay the daemon declined to send, so treat them as history.
      this.finishSubscribe(null, false);
    }
  }

  private handleClose(
    code: number,
    reason: string,
    source?: ClientErrorSource,
    relayOnly = this.transport?.relayOnly === true,
  ): void {
    this.relayOnly = relayOnly;
    if (source?.kind === "relayHostOffline" && !this.transportDegraded) {
      // A fresh dial ends on refusal. Direct routes keep their usual
      // retries, but can still wake early when the relay returns.
      if (relayOnly) this.noteRelayRefusal();
      else this.relayOffline = true;
    }
    try {
      this.clearSession(code, reason, source);
    } finally {
      this.reconnectAfterClose(code, reason, source);
    }
  }

  private clearSession(code: number, reason: string, source?: ClientErrorSource): void {
    this.endSession();
    this.socketOpen = false;
    this.helloSent = false;
    this.holdingSubscribeFinish = false;
    this.deferredSubscribeResult = null;
    this.transportDegraded = false;
    this.transport = null;
    this.stopLiveness();
    this.handshaken = false;
    // A connection that dropped soon after its handshake keeps the backoff it
    // had, so a flapping link slows down instead of retrying every 250 ms.
    if (
      this.onlineAt !== null &&
      Date.now() - this.onlineAt < STABLE_CONNECTION_MS &&
      this.attempt === 0
    ) {
      this.attempt = this.attemptBeforeOnline;
    }
    this.onlineAt = null;
    // The newest evidence wins: a close that says why replaces the recorded
    // reason, unless it only says the link went (a generic kind) and this
    // same socket already said more. A degraded transport's detail ends with
    // it.
    const sameSocket = this.errorSeq === this.socketSeq && this.snapshot.error !== null;
    const replaceError =
      source !== undefined && !(GENERIC_CLOSE_KINDS.has(source.kind) && sameSocket);
    if (replaceError) this.errorSeq = this.socketSeq;
    this.patchSnapshot({
      lastClose: { code, reason },
      downSince: this.snapshot.downSince ?? Date.now(),
      transportDetail: null,
      ...(replaceError ? { error: clientProto("internal", source.kind, source) } : {}),
    });
    // Frames held for this socket's subscribe die with it: the next socket
    // asks from the delivered/acknowledged cursor again, so the daemon replays
    // the same range with a boundary instead of this client guessing at their
    // provenance.
    this.replayBuffer = [];
    this.heldWatermark = 0;
    this.subscribeId = null;
    this.subscribeSince = null;
    // A transport that knows why it closed names a kind, so a request still
    // waiting on it is worded again where it is shown; a socket's bare close
    // reason is shown as sent.
    const dropped = new ReinRequestError(
      source
        ? clientProto("internal", source.kind, source)
        : clientProto("internal", "closed", { message: reason || undefined }),
    );
    DISCONNECTED.add(dropped);
    this.rejectPending(dropped);
  }

  private reconnectAfterClose(code: number, reason: string, source?: ClientErrorSource): void {
    const fatal = FATAL_CLOSE_CODES.get(code);
    if (fatal) {
      this.fatal = true;
      // A typed close that names its own reason (a switched-off computer
      // closes 4403 with `relayHostDisabled`) keeps it; only a close that
      // says nothing more is worded from its code.
      const typed = source && !GENERIC_CLOSE_KINDS.has(source.kind) ? source : null;
      const error = typed
        ? clientProto(fatal.code, typed.kind, typed)
        : clientProto(fatal.code, fatal.kind);
      this.errorSeq = this.socketSeq;
      this.settleHandshakeWaiters(new ReinRequestError(error));
      this.setSnapshot({ status: "offline", error, nextRetryAt: null });
      return;
    }

    if (this.stopped) return;
    // Signed out with no other path: dialing again only repeats the refusal.
    // Wait for a sign-in (CREDENTIALS_CHANGED_EVENT) or the person's Retry.
    if (
      source &&
      (CREDENTIAL_STOP_KINDS.has(source.kind) || source.params?.reason === "signed_out")
    ) {
      this.suspended = true;
      this.setSnapshot({
        status: "offline",
        error: clientProto("internal", source.kind, source),
        nextRetryAt: null,
        latencyMs: null,
      });
      return;
    }
    // rein-connect restarting (1012, ADR-089) is not this link failing:
    // come back after 0–3 s of jitter without growing the backoff.
    const relayRestart =
      code === RELAY_RESTART_CLOSE ||
      reason.includes("relay_restarting") ||
      source?.kind === "relayRestarting";
    if (relayRestart) this.firstRelayRefusalAt = null;
    // The computer dropped a session the app had already opened (P3's
    // `sessionExpired`, ADR-091): a fresh one is all it takes, so dial again
    // at once, without backoff and without counting a failure. Only the
    // first expiry in a row, though: a session that expires again within a
    // few seconds is a loop, and takes the normal backoff.
    const sessionExpired = source?.kind === "sessionExpired";
    const now = Date.now();
    const expiredAgain =
      sessionExpired &&
      this.lastExpiryAt !== null &&
      now - this.lastExpiryAt < SESSION_EXPIRY_WINDOW_MS;
    if (sessionExpired) this.lastExpiryAt = now;
    this.scheduleReconnect({ relayRestart, immediate: sessionExpired && !expiredAgain });
  }

  /**
   * The app came back (foreground, network change, visible again).
   *
   * A closed socket retries at once with the backoff reset. A socket the
   * client believes is open may have died while the device slept, so it is
   * asked something cheap; no answer within 3 s and it is replaced. After a
   * resume from the background (`resume`), the transport also dials a
   * replacement beside the socket when it has not answered within 150 ms
   * (40 ms on the local network), keeping the session, so a dead socket
   * costs one connect rather than a probe timeout first (ADR-113).
   *
   * An attempt still under way when the network changed, or the app was
   * away, may be dialing through a network that is gone. Its transport
   * re-dials when it can; otherwise the attempt starts again, rather than
   * waiting out its open or hello timeout.
   */
  wake(options: { redial?: boolean; resume?: boolean } = {}): void {
    if (this.stopped || this.fatal) return;
    if (this.socketOpen) {
      if (!this.handshaken) {
        this.wakeHello(options);
        return;
      }
      // A network change or an app resume re-dials even on a fresh socket:
      // the paths it used may belong to the network that just went away.
      if (options.resume && this.transport?.resume) this.transport.resume();
      else if (options.redial || options.resume) this.transport?.redialNow?.();
      if (Date.now() - this.lastInboundAt < WAKE_FRESH_MS) return;
      this.probeLink(WAKE_PROBE_MS, false, options.redial === true || options.resume === true);
      return;
    }
    this.retryImmediately(options.redial === true || options.resume === true);
  }

  /**
   * A wake before the handshake finished; see {@link wake}. A plain socket
   * cannot re-dial, so it is replaced, unless it is new or the daemon was
   * heard from just now (a long replay still arriving).
   */
  private wakeHello(options: { redial?: boolean; resume?: boolean }): void {
    if (!options.redial && !options.resume) return;
    if (options.resume && this.transport?.resume) {
      this.transport.resume();
    } else if (this.transport?.redialNow) {
      this.transport.redialNow();
    } else if (
      Date.now() - this.attemptStartedAt >= WAKE_MIN_ATTEMPT_MS &&
      Date.now() - this.lastInboundAt >= WAKE_FRESH_MS
    ) {
      // The next dial starts the backoff over, as after any wake.
      this.attempt = 0;
      this.abandonTransport(this.transport, 4000, "no answer", { kind: "noAnswer" });
    }
  }

  /** Only a retry waiting on a computer known to be offline can skip its
   * delay, on any route. Preserve relay restart jitter. */
  wakeForPresence(): void {
    this.firstRelayRefusalAt = null;
    const offline = this.relayOffline;
    this.relayOffline = false;
    if (offline && this.reconnectTimer) this.retryImmediately();
  }

  /** Without an offline presence report, keep retrying through the
   * registration race. A later refusal can confirm a missed offline push. */
  private noteRelayRefusal(): void {
    const now = Date.now();
    this.firstRelayRefusalAt ??= now;
    if (now - this.firstRelayRefusalAt >= RELAY_REGISTRATION_GRACE_MS) this.noteRelayOffline();
  }

  /** The engine retries degraded paths inside its resume grace. Once the
   * only route is known offline, let the client's safety poll take over. */
  private parkDegradedRelay(): void {
    this.abandonTransport(this.transport, 1011, "host offline", { kind: "relayHostOffline" });
  }

  /** An offline push can arrive after a close has already scheduled a retry. */
  noteRelayOffline(): void {
    if (this.relayOffline) return;
    this.relayOffline = true;
    if (this.transportDegraded && this.transport?.relayOnly) {
      this.parkDegradedRelay();
      return;
    }
    if (!this.relayOnly || !this.reconnectTimer) return;
    this.clearReconnect();
    this.scheduleReconnect();
  }

  /**
   * Retries now and resets the backoff after a browser wake signal.
   * `pathsSuspect`: the network changed or the app was away, so even a first
   * connect may be dialing through a network that is gone.
   */
  private retryImmediately(pathsSuspect = false): void {
    if (this.stopped || this.fatal || this.suspended || this.socketOpen) return;
    // Put away: the network may come and go, and nobody is waiting.
    if (this.retriesHeld()) {
      this.retryHeld ||= this.transport === null;
      return;
    }
    // A wake during the very first connect is not a retry: nothing has failed
    // yet, and turning `connecting` into `degraded` would flash the reconnect
    // banner while the first socket is still opening. Once the client has
    // been ready, or a retry is already under way, wakes retry at once. When
    // its paths are suspect the first connect dials again too, still shown
    // as `connecting`.
    const firstConnect = !this.everReady && this.snapshot.status === "connecting";
    if (firstConnect && !pathsSuspect) return;
    // A fresh attempt is still opening: wakes arrive in bursts (online, then
    // focus, then visibility) and each one must not restart the same attempt.
    if (this.transport && Date.now() - this.attemptStartedAt < WAKE_MIN_ATTEMPT_MS) return;
    // Deterministic offline scenarios opt out of retries entirely.
    if ((this.options.reconnect?.maxAttempts ?? 12) === 0) return;
    this.clearReconnect();
    // Never hold two sockets: this path can fire while an attempt is opening.
    if (this.transport) {
      this.transport.close();
      this.transport = null;
    }
    this.attempt = 0;
    // Stay in the cached `degraded` phase rather than flashing the skeleton.
    // Keep the last reason until the handshake finishes (see `reconnectNow`).
    if (!firstConnect) this.setSnapshot({ status: "degraded", attempt: 0 });
    this.openSocket();
  }

  private installWakeListeners(): void {
    if (this.wakeListenersInstalled) return;
    const hasWindow = typeof window !== "undefined";
    const hasDocument = typeof document !== "undefined";
    if (!hasWindow && !hasDocument) return;
    this.wakeListenersInstalled = true;
    if (hasWindow) {
      window.addEventListener("online", this.onNetworkWake);
      window.addEventListener(NETWORK_CHANGED_EVENT, this.onNetworkWake);
      window.addEventListener("focus", this.onWake);
      window.addEventListener(APP_RESUMED_EVENT, this.onAppResumed);
      window.addEventListener(CREDENTIALS_CHANGED_EVENT, this.onCredentialsChanged);
    }
    if (hasDocument) {
      document.addEventListener("visibilitychange", this.onVisibilityChange);
    }
    // A handoff between networks (Wi-Fi to cellular) often fires no
    // `online` event; the Network Information API's change does, where the
    // browser has it. See `onNetworkInfoChange` for the noise it also sends.
    this.networkInfo = networkInformation();
    this.networkType = this.networkInfo?.type;
    this.networkInfo?.addEventListener("change", this.onNetworkInfoChange);
  }

  private removeWakeListeners(): void {
    if (!this.wakeListenersInstalled) return;
    this.wakeListenersInstalled = false;
    if (typeof window !== "undefined") {
      window.removeEventListener("online", this.onNetworkWake);
      window.removeEventListener(NETWORK_CHANGED_EVENT, this.onNetworkWake);
      window.removeEventListener("focus", this.onWake);
      window.removeEventListener(APP_RESUMED_EVENT, this.onAppResumed);
      window.removeEventListener(CREDENTIALS_CHANGED_EVENT, this.onCredentialsChanged);
    }
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.onVisibilityChange);
    }
    this.networkInfo?.removeEventListener("change", this.onNetworkInfoChange);
    this.networkInfo = null;
  }

  private scheduleReconnect(options: { relayRestart?: boolean; immediate?: boolean } = {}): void {
    if (this.stopped || this.fatal || this.reconnectTimer) return;

    // A relay restart or an expired session is not a failure of this link:
    // it keeps the count.
    if (!options.relayRestart && !options.immediate) this.attempt += 1;
    const maxAttempts = this.options.reconnect?.maxAttempts ?? 12;
    // An explicit zero is the deterministic "give up" used by the offline
    // visual scenario; ordinary clients keep retrying at the capped interval.
    if (maxAttempts === 0) {
      this.setSnapshot({
        status: "offline",
        attempt: this.attempt,
        error: this.snapshot.error ?? clientProto("internal", "offline"),
        downSince: this.snapshot.downSince ?? Date.now(),
        nextRetryAt: null,
      });
      return;
    }

    if (this.retriesHeld()) {
      this.retryHeld = true;
      this.setSnapshot({
        status: "degraded",
        attempt: this.attempt,
        latencyMs: null,
        downSince: this.snapshot.downSince ?? Date.now(),
        nextRetryAt: null,
      });
      return;
    }

    const delay = options.immediate
      ? 0
      : options.relayRestart
        ? RELAY_RESTART_MIN_JITTER_MS +
          Math.round(Math.random() * (RELAY_RESTART_MAX_JITTER_MS - RELAY_RESTART_MIN_JITTER_MS))
        : this.relayOnly && this.relayOffline
          ? OFFLINE_HOST_POLL_MS
          : this.retryDelay(maxAttempts);
    this.setSnapshot({
      status: "degraded",
      attempt: this.attempt,
      latencyMs: null,
      downSince: this.snapshot.downSince ?? Date.now(),
      nextRetryAt: Date.now() + delay,
    });

    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.openSocket();
    }, delay);
  }

  /**
   * The wait before attempt `this.attempt`: about 25 ms for the first, then
   * fast exponential attempts from `baseMs`, then the cap for as long as it
   * takes. The client only stops for a fatal close or an explicit stop.
   */
  private retryDelay(maxAttempts: number): number {
    const base = this.options.reconnect?.baseMs ?? 500;
    const max = this.options.reconnect?.maxMs ?? 15_000;
    const jitter = this.options.reconnect?.jitter ?? 0.3;
    const first = this.options.reconnect?.firstMs ?? Math.min(FIRST_RETRY_MS, base);
    let nominal: number;
    if (this.attempt <= 1) nominal = first;
    else if (this.attempt > maxAttempts) nominal = max;
    else nominal = Math.min(max, base * 2 ** (this.attempt - 2));
    return Math.max(0, Math.round(nominal * (1 + (Math.random() * 2 - 1) * jitter)));
  }

  private clearReconnect(): void {
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
  }

  /**
   * Times one round trip to the daemon now and shows it as the latency.
   *
   * The interval ping does the same every 15 s; this lets a Refresh button
   * show a fresh number instead of waiting for the next tick. Resolves with
   * the round trip, or `null` when the socket is closed or the request fails.
   */
  async measureLatency(): Promise<number | null> {
    if (!this.socketOpen) return null;
    const started = Date.now();
    // The reading this measurement would replace; a newer one (a probe, the
    // transport's own rtt) must survive this one failing.
    const readingAt = this.latencyAt;
    try {
      await this.request(this.probeRequest(), { timeoutMs: 5_000 });
      const latencyMs = Date.now() - started;
      this.latencyAt = Date.now();
      this.patchSnapshot({ latencyMs });
      return latencyMs;
    } catch {
      if (this.latencyAt === readingAt) this.patchSnapshot({ latencyMs: null });
      return null;
    }
  }

  // ---------------------------------------------------------------------
  // Liveness
  // ---------------------------------------------------------------------

  /**
   * Plans the next liveness check from the last frame that arrived.
   *
   * Frames do not reschedule it (terminal output can arrive thousands of
   * times a second); each check reads `lastInboundAt` and plans the next one.
   */
  private scheduleLiveness(): void {
    if (this.livenessTimer) clearTimeout(this.livenessTimer);
    this.livenessTimer = null;
    if (!this.socketOpen || !this.handshaken || this.stopped) return;
    // A degraded transport is re-dialing inside its resume grace (ADR-091);
    // liveness has nothing to do until it reports online again, which
    // restarts it, or closes.
    if (this.transportDegraded) return;
    if (!this.latencyTimer && !this.background) {
      this.latencyTimer = setInterval(() => this.refreshLatency(), LATENCY_REFRESH_MS);
    }
    const idle = Date.now() - this.lastInboundAt;
    const probeAfter = this.idleProbeMs();
    const deadAfter = this.deadMs();
    const delay =
      idle < probeAfter ? probeAfter - idle : idle < deadAfter ? deadAfter - idle : 1_000;
    this.livenessDueAt = Date.now() + delay;
    this.livenessTimer = setTimeout(() => this.checkLiveness(), delay);
  }

  /**
   * Nothing for 10 s: ask the daemon something cheap. Nothing at all for
   * 15 s: the socket is dead even if it never said so, so replace it. A check
   * that ran far later than planned means this device was asleep; the
   * silence was ours, so probe before deciding.
   */
  private checkLiveness(): void {
    this.livenessTimer = null;
    if (!this.socketOpen || !this.handshaken) return;
    const now = Date.now();
    const slept = this.livenessDueAt !== null && now - this.livenessDueAt > SLEEP_GAP_MS;
    this.livenessDueAt = null;
    const idle = now - this.lastInboundAt;
    const deadAfter = this.deadMs();
    // While the transport says it is degraded it is re-dialing its paths
    // within its resume grace (ADR-091); tearing it down would throw that
    // session away, so liveness waits for it to recover or close.
    if (!this.probing && !this.transportDegraded) {
      if (slept) {
        this.probeLink(WAKE_PROBE_MS, true);
      } else if (idle >= deadAfter) {
        if (this.keepFreshPath()) return;
        if (!this.transport?.redialNow) {
          this.dropDeadLink();
          return;
        }
        this.probeLink(WAKE_PROBE_MS, true);
      } else if (idle >= this.idleProbeMs()) {
        this.probeLink(deadAfter - idle);
      }
    }
    this.scheduleLiveness();
  }

  private idleProbeMs(): number {
    return this.background ? BACKGROUND_IDLE_PROBE_MS : IDLE_PROBE_MS;
  }

  private deadMs(): number {
    return this.background ? BACKGROUND_DEAD_MS : LIVENESS_DEAD_MS;
  }

  /**
   * Keeps this connection in the background, or brings it to the front
   * (ADR-115). In the background it probes a quiet link every minute instead
   * of every 10 s and does not refresh the shown latency. Coming to the
   * front, a link quiet for longer than the foreground allows is probed at
   * once, so the computer just opened is known to answer.
   */
  setBackground(background: boolean): void {
    if (this.background === background) return;
    this.background = background;
    if (!background && this.relayOnly && this.relayOffline) this.wakeForPresence();
    if (background && this.latencyTimer) {
      clearInterval(this.latencyTimer);
      this.latencyTimer = null;
    }
    // A background link may have been quiet for longer than the foreground
    // would call dead. It is asked once, plainly, rather than judged on a
    // silence the background allowed.
    if (
      !background &&
      this.socketOpen &&
      this.handshaken &&
      !this.probing &&
      !this.transportDegraded &&
      Date.now() - this.lastInboundAt >= IDLE_PROBE_MS
    ) {
      this.probeLink(LIVENESS_DEAD_MS);
    }
    if (this.livenessTimer) this.scheduleLiveness();
  }

  /**
   * The app is put away (ADR-221, ADR-297): with `needed` set, a connection
   * that is down is not dialed again, whatever wakes it, unless `needed()`
   * says something still waits for it or an upload is running. The dial under
   * way finishes, and an open connection stays. `null` is the app coming
   * back: a dial that was held starts at once.
   */
  holdRetries(needed: (() => boolean) | null): void {
    this.retryNeeded = needed;
    if (this.retriesHeld()) {
      if (!this.reconnectTimer) return;
      this.clearReconnect();
      this.retryHeld = true;
      this.patchSnapshot({ nextRetryAt: null });
      return;
    }
    if (this.retryHeld) this.retryImmediately(true);
  }

  /** Something needs this connection until the returned function is called (an upload). */
  needLink(): () => void {
    this.linkUsers += 1;
    if (this.retryHeld) this.retryImmediately(true);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.linkUsers -= 1;
    };
  }

  private retriesHeld(): boolean {
    return this.retryNeeded !== null && this.linkUsers === 0 && !this.retryNeeded();
  }

  /** Whether this connection is kept in the background (ADR-115). */
  isBackground(): boolean {
    return this.background;
  }

  /**
   * Keeps the shown latency current on a link that is never idle (the idle
   * probe measures it otherwise), unless the transport reports its own.
   */
  private refreshLatency(): void {
    if (
      this.busySince !== null ||
      this.transportRtt ||
      this.probing ||
      !this.socketOpen ||
      !this.handshaken
    )
      return;
    // Nobody sees the figure while the page is hidden; liveness has its own
    // checks, so the ping waits until the page is shown again.
    if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
    if (Date.now() - this.latencyAt < LATENCY_REFRESH_MS - 1_000) return;
    void this.measureLatency();
  }

  private stopLiveness(): void {
    if (this.livenessTimer) clearTimeout(this.livenessTimer);
    this.livenessTimer = null;
    if (this.latencyTimer) clearInterval(this.latencyTimer);
    this.latencyTimer = null;
    this.livenessDueAt = null;
    this.busySince = null;
    this.probing = false;
  }

  /**
   * Asks the daemon one cheap question with a deadline.
   *
   * Any answer, even a refusal, proves the link. No answer in time asks the
   * transport to re-dial its paths (`redialNow`, which keeps the session and
   * its resume grace) and probes once more; only when that also goes
   * unanswered, or the transport cannot re-dial, is the socket replaced.
   * `redialBefore` re-dials first, for a network change, where the old
   * paths are probably gone already. An app resume has already re-dialed
   * through `transport.resume()` and passes `afterRedial` instead. A frame of any kind
   * since the probe went out proves the link, and a deadline that passed
   * while the device slept is retried, never judged (ADR-092).
   */
  private probeLink(waitMs: number, redialBefore = false, afterRedial = false): void {
    if (this.probing || !this.socketOpen || !this.handshaken) return;
    if (this.busySince !== null && this.keepFreshPath()) return;
    const transport = this.transport;
    if (!transport) return;
    this.probing = true;
    // On a poor relay link the transport judges the path itself, sooner.
    const slack = transport.slackMs?.() ?? 0;
    const deadlineMs = slack > 0 ? Math.max(waitMs + slack, 28_000) : waitMs;
    if (redialBefore) transport.redialNow?.();
    const redialed = afterRedial || (redialBefore && transport.redialNow !== undefined);
    const started = Date.now();
    this.dispatch(this.probeRequest(), { timeoutMs: Math.max(1, deadlineMs), final: true }).then(
      () => {
        if (this.transport !== transport) return;
        this.probing = false;
        this.latencyAt = Date.now();
        this.patchSnapshot({ latencyMs: Date.now() - started });
      },
      (error: unknown) => {
        if (this.transport !== transport) return;
        this.probing = false;
        const kind =
          error instanceof ReinRequestError ? clientSource(error.proto)?.kind : undefined;
        // A daemon's own refusal is an answer; a dropped socket is already
        // being handled by its close.
        if (kind !== "requestTimeout") return;
        // Any frame since the probe went out proves the link, whatever
        // happened to this one request.
        if (this.lastInboundAt > started) return;
        // The transport is re-dialing on its own: its own close ends it.
        if (this.transportDegraded) return;
        // The deadline passed while this device slept: the silence was ours,
        // so ask again rather than judging the link by it.
        if (Date.now() - (started + deadlineMs) > SLEEP_GAP_MS) {
          this.probeLink(WAKE_PROBE_MS, true, afterRedial);
          return;
        }
        if (this.keepFreshPath()) return;
        if (!redialed && transport.redialNow) {
          this.probeLink(WAKE_PROBE_MS, true, true);
          return;
        }
        this.dropDeadLink();
      },
    );
  }

  /**
   * The cheapest question that proves the daemon is there: `ping`, which a
   * daemon that reports it answers ahead of a slow request (ADR-204), or
   * `list_hosts` for an older one.
   */
  private probeRequest(): Extract<ClientRequest, { type: "ping" | "list_hosts" }> {
    return this.pingSupported ? { type: "ping" } : { type: "list_hosts" };
  }

  /** Latest bulk record or reply fragment on this session, excluding pings and siblings. */
  bulkProgressAt(): number {
    return Math.max(
      this.transport?.lastBulkAt?.() ?? Number.NEGATIVE_INFINITY,
      this.receivedChunk?.at ?? Number.NEGATIVE_INFINITY,
    );
  }

  /** Authenticated control packets can still arrive while a daemon request
   * blocks list_hosts. Recheck path freshness without queuing more requests
   * or moving the deadline forward until an application frame arrives. */
  private keepFreshPath(): boolean {
    const since = this.busySince ?? this.lastInboundAt;
    const now = Date.now();
    const age = now - this.bulkProgressAt();
    const downloading = age >= 0 && age < BULK_PROGRESS_MS;
    if (now - since >= (downloading ? BULK_READ_LIMIT_MS : BUSY_LIMIT_MS)) return false;
    if (!downloading && !this.transport?.hasFreshPacket?.()) return false;
    this.busySince = since;
    this.scheduleLiveness();
    return true;
  }

  /** Replaces a socket that stopped answering, as if it had closed. */
  private dropDeadLink(): void {
    this.abandonTransport(this.transport, 4000, "no answer", { kind: "noAnswer" });
  }

  /**
   * Closes `transport` and runs the close path for it, as if it had closed
   * on its own: our own `close()` reports nothing, so without this the
   * client would keep a closed socket as its open one. Does nothing when a
   * newer attempt already replaced it.
   */
  private abandonTransport(
    transport: Transport | null,
    code: number,
    reason: string,
    source?: ClientErrorSource,
  ): void {
    if (!transport || this.transport !== transport) return;
    const relayOnly = this.transport.relayOnly === true;
    this.transport = null;
    this.socketSeq += 1;
    transport.close();
    this.handleClose(code, reason, source, relayOnly);
  }

  private rejectPending(error: ReinRequestError): void {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(error);
    }
    this.pending.clear();
  }

  private setSnapshot(next: Partial<ConnectionSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...next };
    emit(this.statusListeners, this.snapshot);
  }

  private patchSnapshot(next: Partial<ConnectionSnapshot>): void {
    const changed = (Object.keys(next) as Array<keyof ConnectionSnapshot>).some(
      (key) => this.snapshot[key] !== next[key],
    );
    if (!changed) return;
    this.setSnapshot(next);
  }
}

export function createReinClient(options: ClientOptions): ReinClient {
  return new ReinClient(options);
}
