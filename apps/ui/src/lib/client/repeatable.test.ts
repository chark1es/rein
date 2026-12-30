import { readFileSync } from "node:fs";
import { describe, expect, expectTypeOf, it } from "vitest";

import type { ClientRequest, McpRequest } from "@/gen";
import { isIdempotent } from "./client";
import { REPEATABLE_MCP_REQUESTS, REPEATABLE_REQUESTS } from "./repeatable";

/**
 * Every request a dropped connection must not send again by itself: it
 * changes something, starts work, streams its answer or wraps another
 * request. The keyed ones (`create_thread`, `send_message`, the `once`
 * actions) have rules of their own in `isIdempotent`.
 *
 * A new request goes here or in `REPEATABLE_REQUESTS`; the tests below fail
 * until it does.
 */
const NOT_REPEATABLE = [
  "abort_upload",
  "add_acp_agent",
  "add_project",
  "add_proxy_profile",
  "add_text_generator",
  "answer_secret_request",
  "app_appearance",
  "apply_proxy_overrides",
  "archive_thread",
  "begin_upload",
  "browser",
  "cancel_connect_sign_in",
  "cancel_direct_pairing",
  "cancel_harness_setup",
  "cancel_host_update",
  "cancel_project_clone",
  "cancel_resume",
  "cancel_thread_move",
  "check_secret_reference",
  "clear_worktrees",
  "commit_host_update",
  "commit_upload",
  "compact_thread",
  "confirm_pairing",
  "continue_thread",
  "answer_interrupted_question",
  "create_direct_pairing",
  "create_schedule",
  "create_thread",
  "delete_issue_filter",
  "delete_schedule",
  "devices",
  "discard_recording",
  "dismiss_guest_request",
  "enhance_prompt",
  "fail_over",
  "force_stop_agent",
  "forge_act_on_pr",
  "forge_add_account",
  "forge_apply_pr_lifecycle",
  "forge_comment",
  "forge_comment_issue",
  "forge_create_issue",
  "forge_device_flow_poll",
  "forge_device_flow_start",
  "forge_hand_pr_to_agent",
  "forge_import_cli",
  "forge_merge_pr_stack",
  "forge_open_pr",
  "forge_open_pr_artifact",
  "forge_read_pr_artifact",
  "forge_remove_account",
  "forge_reply",
  "forge_rerun_checks",
  "forge_restack_prs",
  "forge_update_issue",
  "forge_write_pr",
  "fork_thread",
  "fs_create",
  "fs_delete",
  "fs_download",
  "fs_rename",
  "fs_restore",
  "fs_search",
  "fs_search_cancel",
  "fs_unwatch",
  "fs_watch",
  "fs_write",
  "generate_git_commit_message",
  "generate_pull_request_text",
  "git_commit",
  "git_create_branch",
  "git_fetch",
  "git_pull",
  "git_push",
  "hello",
  "hold_installs_for_restart",
  "home_widgets",
  "import_sessions",
  "install_acp_registry_agent",
  "install_harness",
  "instructions",
  "interrupt",
  "jira_comment_issue",
  "jira_connect",
  "jira_create_issue",
  "jira_remove_account",
  "jira_set_project_binding",
  "jira_transition_issue",
  "jira_update_issue",
  "linear_comment_issue",
  "linear_connect",
  "linear_create_issue",
  "linear_remove_account",
  "linear_set_project_team",
  "link_issue",
  "link_pull_request",
  "local_servers",
  "local_speech",
  "mark_thread_unread",
  "mcp",
  "mcp_remove",
  "mcp_upsert",
  "memory",
  "move_thread_to_computer",
  "move_thread_to_project",
  "once",
  "pairing_confirmations",
  "pick_proxy_failover",
  "pin_group_member",
  "pin_thread",
  "ping",
  "plan_acp_registry_install",
  "prepare_host_update",
  "probe_acp_agent",
  "project_folders",
  "queue_message",
  "reclaim_journal_space",
  "regenerate_thread_title",
  "release_install_hold",
  "remove_acp_agent",
  "remove_project",
  "remove_proxy_profile",
  "remove_text_generator",
  "rename_project",
  "rename_thread",
  "rename_thread_group",
  "reorder_active_thread",
  "reorder_pinned_thread",
  "respond_approval",
  "restore_worktree",
  "resume_now",
  "retry_damaged_thread",
  "revoke_direct_device",
  "rewind_thread",
  "rotate_schedule_webhook",
  "run_project_action",
  "run_schedule_now",
  "save_issue_filter",
  "scan_session_imports",
  "send_guest_request",
  "send_message",
  "server_browser",
  "set_account_limits_settings",
  "set_agent_alert_settings",
  "set_auto_resume_policy",
  "set_compaction_checkpoints",
  "set_computer_name",
  "set_dictation_settings",
  "set_git_fork_prs_enabled",
  "set_guest_settings",
  "set_hidden_usage_models",
  "set_machine_appearance",
  "set_network_access",
  "set_project_config_defaults",
  "set_project_config_overrides",
  "set_project_config_trust",
  "set_project_settings",
  "set_proxy_harness_override",
  "set_rewind_settings_enabled",
  "set_schedule_enabled",
  "set_text_generation_settings",
  "set_thread_auto_settle",
  "set_thread_continue_after_restart",
  "set_thread_fast",
  "set_thread_group",
  "set_thread_groups_enabled",
  "set_thread_lifecycle_settings",
  "set_thread_model",
  "set_thread_moves_enabled",
  "set_thread_reasoning_effort",
  "set_thread_runtime_mode",
  "set_thread_tab",
  "set_up_worktree",
  "set_usage_model_merges",
  "set_usage_prices",
  "set_worktree_settings",
  "settle_thread",
  "share_thread_with_guest",
  "sign_in_harness",
  "skills_add",
  "skills_add_package",
  "skills_disabled_action",
  "skills_import_commit",
  "skills_import_preview",
  "skills_list_package",
  "skills_remove",
  "skills_resolve_conflict",
  "skills_resolve_duplicate",
  "skills_set_enabled",
  "skills_set_managed",
  "skills_set_managed_labs",
  "skills_set_on",
  "skills_sync_now",
  "skills_update",
  "snooze",
  "start_connect_sign_in",
  "start_on_pull_request",
  "start_project_clone",
  "start_side_chat",
  "stop_guest_sharing",
  "subagent",
  "submit_harness_sign_in_code",
  "subscribe",
  "switch_thread_harness",
  "terminal_ack",
  "terminal_attach",
  "terminal_close",
  "terminal_detach",
  "terminal_open",
  "terminal_resize",
  "test_proxy_profile",
  "test_text_generator",
  "thread_goal",
  "thread_move_options",
  "transcribe_audio",
  "turn_chat_into_project",
  "unarchive_thread",
  "ungroup_threads",
  "unlink_issue",
  "unlink_pull_request",
  "unpin_thread",
  "unsettle_thread",
  "unwatch_pull_request",
  "update_acp_agent",
  "update_harness",
  "update_proxy_profile",
  "update_schedule",
  "update_text_generator",
  "usage_query",
  "vault",
  "visit_thread",
  "voice_words",
  "watch_pull_request",
  "watch_threads",
  "workflow",
] as const satisfies readonly ClientRequest["type"][];

const NOT_REPEATABLE_MCP = [
  "agent_tools",
  "apply_import",
  "call_app_tool",
  "confirm_sync_machine",
  "create",
  "finish_sign_in",
  "import",
  "outside_agent_settings",
  "pending_approvals",
  "remove",
  "resolve_conflict",
  "resolve_sync",
  "respond_approval",
  "respond_outside_agent_sign_in",
  "revoke_outside_agent",
  "set_agent_capability",
  "set_agent_tools_enabled",
  "set_apps_enabled",
  "set_council_settings",
  "set_enabled",
  "set_outside_agent_settings_enabled",
  "share",
  "sign_in",
  "sign_out",
  "sync_status",
  "test_call",
  "unshare",
  "update",
  "upsert",
] as const satisfies readonly McpRequest["type"][];

/** The request types a generated protocol file names, sorted. */
function generated(name: "ClientRequest" | "McpRequest"): string[] {
  const source = readFileSync(new URL(`../../gen/${name}.ts`, import.meta.url), "utf8");
  return [...source.matchAll(/\{ "type": "([a-z_]+)"/g)].map(([, type]) => type as string).sort();
}

describe("which requests a dropped connection sends again", () => {
  it("makes every request choose, once", () => {
    expectTypeOf<
      Exclude<
        ClientRequest["type"],
        (typeof REPEATABLE_REQUESTS)[number] | (typeof NOT_REPEATABLE)[number]
      >
    >().toBeNever();
    expect([...REPEATABLE_REQUESTS, ...NOT_REPEATABLE].sort()).toEqual(generated("ClientRequest"));
  });

  it("makes every request inside an mcp one choose, once", () => {
    expectTypeOf<
      Exclude<
        McpRequest["type"],
        (typeof REPEATABLE_MCP_REQUESTS)[number] | (typeof NOT_REPEATABLE_MCP)[number]
      >
    >().toBeNever();
    expect([...REPEATABLE_MCP_REQUESTS, ...NOT_REPEATABLE_MCP].sort()).toEqual(
      generated("McpRequest"),
    );
  });

  it("repeats every listed read, whatever the daemon reports", () => {
    for (const type of REPEATABLE_REQUESTS) {
      expect(isIdempotent({ type } as ClientRequest, false, false), type).toBe(true);
    }
    for (const type of REPEATABLE_MCP_REQUESTS) {
      const body = { type: "mcp", request: { type } } as ClientRequest;
      expect(isIdempotent(body, false, false), type).toBe(true);
    }
  });

  it("repeats nothing else by itself", () => {
    for (const type of NOT_REPEATABLE) {
      // An envelope never repeats on the strength of a name inside it.
      const body = { type, request: { type: "sync_status" } } as unknown as ClientRequest;
      expect(isIdempotent(body, false, false), type).toBe(false);
    }
    for (const type of NOT_REPEATABLE_MCP) {
      const body = { type: "mcp", request: { type } } as ClientRequest;
      expect(isIdempotent(body, false, false), type).toBe(false);
    }
  });
});
