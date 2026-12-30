import type { ClientRequest, McpRequest } from "@/gen";

/**
 * Reads the client sends again when the connection drops before their answer.
 *
 * Named one by one: a request belongs here only when the daemon can run it
 * twice and nothing differs but the time it took. One that changes something,
 * starts work, streams its answer or wraps another request stays out, however
 * its name reads. `repeatable.test.ts` makes every new request choose.
 */
export const REPEATABLE_REQUESTS = [
  // The computer, its settings and its devices.
  "browse_directories",
  "get_account_limits",
  "get_account_limits_settings",
  "get_agent_alert_settings",
  "get_compaction_settings",
  "get_dictation_settings",
  "get_git_settings",
  "get_guest_settings",
  "get_journal_space",
  "get_limits",
  "get_machine_capacity",
  "get_network_access",
  "get_relay_status",
  "get_rewind_settings",
  "get_secrets_status",
  "get_text_generation_settings",
  "get_thread_lifecycle_settings",
  "get_usage",
  "get_usage_prices",
  "get_worktree_cleanup",
  "get_worktree_settings",
  "list_direct_devices",
  "list_hosts",
  "list_resets",
  "list_text_generators",
  "list_worktrees",
  "session_import_status",
  "terminal_list",
  "terminal_shells",

  // Harnesses, models and tools.
  "get_acp_agent",
  "get_harness_setup",
  "list_acp_agents",
  "list_acp_registry",
  "list_failover_options",
  "list_harness_commands",
  "list_harness_models",
  "list_harness_versions",
  "list_provider_catalog",
  "list_proxy_limits",
  "list_proxy_models",
  "list_proxy_profiles",
  "mcp_list",
  "skills_conflicts",
  "skills_diff",
  "skills_list",
  "skills_managed_preview",

  // Threads, projects and schedules.
  "get_guest_sharing",
  "get_project_config",
  "get_project_config_defaults",
  "get_project_settings",
  "get_schedule_webhook_url",
  "get_thread",
  "get_thread_queue",
  "list_project_action_runs",
  "list_project_clones",
  "list_projects",
  "list_schedule_runs",
  "list_schedules",
  "list_threads",
  "list_damaged_threads",
  "export_damaged_thread",
  "rewind_plan",
  "search_threads",

  // Attachments. Only the answer to `get_blob` is asked for again; whoever
  // reads its bytes deals with the ones that were cut off.
  "get_blob",
  "query_upload",
  // Keeps one copy per image, so a second ask finds the first one's.
  "resolve_message_image",

  // Workspace files. Not `fs_search` or `fs_download`, which stream, nor
  // `fs_watch`, which `fsWatch.ts` sends again itself.
  "fs_branches",
  "fs_diff",
  "fs_diff_commits",
  "fs_diff_files",
  "fs_find_files",
  "fs_list",
  "fs_read",
  "fs_turn_changes",

  // Git, forges and issue trackers. Not `git_fetch`, which moves refs, nor
  // the two artifact reads, which can download the artifact first.
  "forge_detect_repo",
  "forge_get_issue",
  "forge_get_pr",
  "forge_get_pr_diff",
  "forge_get_pr_lifecycle",
  "forge_get_pr_review_tools",
  "forge_get_pr_stack",
  "forge_list_accounts",
  "forge_list_checks",
  "forge_list_issue_comments",
  "forge_list_issues",
  "forge_list_pr_artifacts",
  "forge_list_pr_choices",
  "forge_list_pr_comments",
  "forge_list_pr_commits",
  "forge_list_prs",
  "forge_pr_actions",
  "forge_repo_info",
  "git_status",
  "jira_get_issue",
  "jira_list_accounts",
  "jira_list_issue_types",
  "jira_list_issues",
  "jira_list_projects",
  "jira_project_bindings",
  "linear_get_issue",
  "linear_list_accounts",
  "linear_list_issues",
  "linear_list_teams",
  "linear_project_teams",
  "list_issue_filters",
  "list_pr_threads",
  "list_thread_issues",
  "list_thread_pull_requests",
] as const satisfies readonly ClientRequest["type"][];

/** The reads inside an `mcp` request that may be sent again the same way. */
export const REPEATABLE_MCP_REQUESTS = [
  "get_app_tool",
  "list_outside_agent_sign_ins",
  "list_outside_agents",
  "list_servers",
  // May start a configured server to ask it; a second ask changes nothing more.
  "list_tools",
  "read_app_document",
  "read_app_resource",
] as const satisfies readonly McpRequest["type"][];

const REPEATABLE: ReadonlySet<ClientRequest["type"]> = new Set(REPEATABLE_REQUESTS);
const REPEATABLE_MCP: ReadonlySet<McpRequest["type"]> = new Set(REPEATABLE_MCP_REQUESTS);

/**
 * Whether `body` only reads, so a second copy is harmless. Of the requests
 * that wrap another one, only `mcp` is looked into; the rest never repeat.
 */
export function isRepeatableRead(body: ClientRequest): boolean {
  if (body.type === "mcp") return !!body.request && REPEATABLE_MCP.has(body.request.type);
  return REPEATABLE.has(body.type);
}
