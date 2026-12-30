import { forgeLabel } from "@/features/forge/store";
import type {
  ClientRequest,
  ForgeAccount,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeIssue,
  ForgeIssueCapabilities,
  ForgeIssueComment,
  ForgeIssueCommentPage,
  ForgeIssueFilter,
  ForgeIssueState,
  ForgeIssueSummary,
  ForgeIssueUpdate,
  ForgeRepoRef,
  IssueScope,
  JiraAccount,
  LinearAccount,
  LinearIssue,
  LinearIssueComment,
  LinearIssueSummary,
  LinearProjectTeam,
  LinearTeam,
  LinearTeamChoice,
  NewIssue,
  ResponseBody,
  SavedIssueFilter,
  ThreadIssue,
} from "@/gen";
import { formatDateTime, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";

export type IssueRequest = (request: ClientRequest) => Promise<ResponseBody>;

/** One row in the Issues list, whichever tracker it came from. */
export type IssueRow = {
  key: string;
  accountId: string;
  scope: IssueScope;
  /** Forge number as a string, or the Linear or Jira issue id. */
  id: string;
  number: string;
  title: string;
  state: ForgeIssueState;
  author: string;
  labels: Array<{ name: string; color: string | null }>;
  assignees: string[];
  commentCount: number;
  updatedAt: string;
  webUrl: string;
  tracker: string;
  repository: string | null;
};

export type TrackerKind = "forge" | "linear" | "jira";

/** The tracker an Issues group belongs to. */
export type TrackerGroup = {
  key: string;
  label: string;
  accountId: string;
  kind: TrackerKind;
  rows: IssueRow[];
  hasMore: boolean;
  loading: boolean;
  error: string | null;
};

export class IssueApi {
  constructor(private readonly request: IssueRequest) {}

  protected async call<K extends ResponseBody["type"]>(
    request: ClientRequest,
    type: K,
  ): Promise<Extract<ResponseBody, { type: K }>> {
    const response = await this.request(request);
    if (response.type !== type) {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`expected ${type}, got ${response.type}`);
    }
    return response as Extract<ResponseBody, { type: K }>;
  }

  async forgeAccounts(): Promise<{
    accounts: ForgeAccount[];
    capabilities: ForgeCapabilityEntry[];
    linear: ForgeCapabilities | null;
  }> {
    const response = await this.call({ type: "forge_list_accounts" }, "forge_accounts");
    return {
      accounts: response.accounts,
      capabilities: response.capabilities,
      linear: response.linear ?? null,
    };
  }

  async detectRepo(workspace: string): Promise<ForgeRepoRef | null> {
    const response = await this.call({ type: "forge_detect_repo", workspace }, "forge_repos");
    return response.repos[0]?.repo ?? null;
  }

  async listForgeIssues(
    accountId: string,
    repo: ForgeRepoRef,
    filter: ForgeIssueFilter,
    page: number,
    query: string | null,
  ): Promise<{ issues: ForgeIssueSummary[]; page: number; hasMore: boolean; readOnly: boolean }> {
    const response = await this.call(
      { type: "forge_list_issues", account_id: accountId, repo, filter, page, query },
      "forge_issues",
    );
    return {
      issues: response.issues,
      page: response.page,
      hasMore: response.has_more,
      readOnly: response.read_only,
    };
  }

  async getForgeIssue(
    accountId: string,
    repo: ForgeRepoRef,
    number: number,
  ): Promise<{ issue: ForgeIssue; readOnly: boolean }> {
    const response = await this.call(
      { type: "forge_get_issue", account_id: accountId, repo, number },
      "forge_issue",
    );
    return { issue: response.issue, readOnly: response.read_only };
  }

  async forgeIssueComments(
    accountId: string,
    repo: ForgeRepoRef,
    number: number,
    cursor: string | null,
  ): Promise<ForgeIssueCommentPage> {
    const response = await this.call(
      { type: "forge_list_issue_comments", account_id: accountId, repo, number, cursor },
      "forge_issue_comments",
    );
    return response.page;
  }

  async commentForgeIssue(
    accountId: string,
    repo: ForgeRepoRef,
    number: number,
    body: string,
  ): Promise<ForgeIssueComment> {
    const response = await this.call(
      { type: "forge_comment_issue", account_id: accountId, repo, number, body },
      "forge_issue_comment_posted",
    );
    return response.comment;
  }

  async updateForgeIssue(
    accountId: string,
    repo: ForgeRepoRef,
    number: number,
    update: ForgeIssueUpdate,
  ): Promise<{ issue: ForgeIssue; readOnly: boolean }> {
    const response = await this.call(
      { type: "forge_update_issue", account_id: accountId, repo, number, update },
      "forge_issue",
    );
    return { issue: response.issue, readOnly: response.read_only };
  }

  async createForgeIssue(
    accountId: string,
    repo: ForgeRepoRef,
    issue: NewIssue,
  ): Promise<ForgeIssue> {
    const response = await this.call(
      { type: "forge_create_issue", account_id: accountId, repo, issue },
      "forge_issue",
    );
    return response.issue;
  }

  /** `expected` is the team that was on screen; the daemon refuses another one (ADR-324). */
  async createLinearIssue(
    projectId: string,
    issue: NewIssue,
    expected?: LinearTeamChoice,
  ): Promise<LinearIssue> {
    const response = await this.call(
      {
        type: "linear_create_issue",
        project_id: projectId,
        issue,
        ...(expected ? { expected } : {}),
      },
      "linear_issue",
    );
    return response.issue;
  }

  async issueFilters(): Promise<SavedIssueFilter[]> {
    const response = await this.call({ type: "list_issue_filters" }, "issue_filters");
    return response.filters;
  }

  /** Saves a new filter, or changes the one `filterId` names. */
  async saveIssueFilter(
    filterId: string | null,
    name: string,
    filter: ForgeIssueFilter,
    query: string | null,
  ): Promise<SavedIssueFilter[]> {
    const response = await this.call(
      { type: "save_issue_filter", filter_id: filterId, name, filter, query },
      "issue_filters",
    );
    return response.filters;
  }

  async deleteIssueFilter(filterId: string): Promise<SavedIssueFilter[]> {
    const response = await this.call(
      { type: "delete_issue_filter", filter_id: filterId },
      "issue_filters",
    );
    return response.filters;
  }

  async linearAccounts(): Promise<LinearAccount[]> {
    const response = await this.call({ type: "linear_list_accounts" }, "linear_accounts");
    return response.accounts;
  }

  async connectLinear(apiKey: string): Promise<LinearAccount[]> {
    const response = await this.call(
      { type: "linear_connect", api_key: apiKey },
      "linear_accounts",
    );
    return response.accounts;
  }

  async removeLinear(accountId: string): Promise<void> {
    await this.call({ type: "linear_remove_account", account_id: accountId }, "ack");
  }

  async linearTeams(accountId: string): Promise<LinearTeam[]> {
    const response = await this.call(
      { type: "linear_list_teams", account_id: accountId },
      "linear_teams",
    );
    return response.teams;
  }

  async projectTeams(): Promise<LinearProjectTeam[]> {
    const response = await this.call({ type: "linear_project_teams" }, "linear_project_teams");
    return response.teams;
  }

  async setProjectTeam(
    projectId: string,
    team: LinearProjectTeam | null,
  ): Promise<LinearProjectTeam[]> {
    const response = await this.call(
      { type: "linear_set_project_team", project_id: projectId, team },
      "linear_project_teams",
    );
    return response.teams;
  }

  async listLinearIssues(
    projectId: string,
    filter: ForgeIssueFilter,
    cursor: string | null,
    query: string | null,
  ): Promise<{
    issues: LinearIssueSummary[];
    nextCursor: string | null;
    readOnly: boolean;
    /** Where the page was read; null from an older daemon. */
    from: LinearTeamChoice | null;
  }> {
    const response = await this.call(
      { type: "linear_list_issues", project_id: projectId, filter, cursor, query },
      "linear_issues",
    );
    return {
      issues: response.issues,
      nextCursor: response.next_cursor,
      readOnly: response.read_only,
      from: response.from ?? null,
    };
  }

  async getLinearIssue(
    accountId: string,
    issueId: string,
    commentsAfter: string | null,
  ): Promise<{ issue: LinearIssue; readOnly: boolean }> {
    const response = await this.call(
      {
        type: "linear_get_issue",
        account_id: accountId,
        issue_id: issueId,
        comments_after: commentsAfter,
      },
      "linear_issue",
    );
    return { issue: response.issue, readOnly: response.read_only };
  }

  async commentLinearIssue(
    accountId: string,
    issueId: string,
    body: string,
  ): Promise<LinearIssueComment> {
    const response = await this.call(
      { type: "linear_comment_issue", account_id: accountId, issue_id: issueId, body },
      "linear_issue_comment_posted",
    );
    return response.comment;
  }

  async threadIssues(threadId: string): Promise<ThreadIssue[]> {
    const response = await this.call(
      { type: "list_thread_issues", thread_id: threadId },
      "thread_issues",
    );
    return response.issues;
  }

  async linkIssue(
    threadId: string,
    accountId: string,
    scope: IssueScope,
    issueId: string,
  ): Promise<ThreadIssue> {
    const response = await this.call(
      { type: "link_issue", thread_id: threadId, account_id: accountId, scope, issue_id: issueId },
      "thread_issue",
    );
    return response.issue;
  }

  async unlinkIssue(threadId: string, scope: IssueScope, issueId: string): Promise<void> {
    await this.call({ type: "unlink_issue", thread_id: threadId, scope, issue_id: issueId }, "ack");
  }
}

export function forgeIssueRow(accountId: string, issue: ForgeIssueSummary): IssueRow {
  return {
    key: `forge:${issue.repo.base_url}:${issue.repo.owner}/${issue.repo.repo}#${issue.number}`,
    accountId,
    scope: { tracker: "forge", repo: issue.repo },
    id: String(issue.number),
    number: `#${issue.number}`,
    title: issue.title,
    state: issue.state,
    author: issue.author,
    labels: issue.labels.map((label) => ({ name: label.name, color: label.color })),
    assignees: issue.assignees.map((person) => person.login),
    commentCount: issue.comment_count,
    updatedAt: issue.updated_at ?? "",
    webUrl: issue.web_url,
    tracker: `${issue.repo.owner}/${issue.repo.repo}`,
    repository: `${issue.repo.owner}/${issue.repo.repo}`,
  };
}

/** Linear's completed, canceled and duplicate families are all closed. */
export function linearStateIsClosed(state: LinearIssueSummary["state_type"]): boolean {
  return state === "completed" || state === "canceled" || state === "duplicate";
}

export function linearIssueRow(accountId: string, issue: LinearIssueSummary): IssueRow {
  return {
    key: `linear:${issue.id}`,
    accountId,
    scope: { tracker: "linear", team_id: issue.team_id },
    id: issue.id,
    number: issue.identifier,
    title: issue.title,
    state: linearStateIsClosed(issue.state_type) ? "closed" : "open",
    author: "",
    labels: issue.labels.map((name) => ({ name, color: null })),
    assignees: issue.assignees,
    commentCount: 0,
    updatedAt: issue.updated_at ?? "",
    webUrl: issue.url,
    tracker: issue.team_key,
    repository: null,
  };
}

/** The names in a comma-separated field. */
export function nameList(value: string): string[] {
  return value
    .split(",")
    .map((name) => name.trim())
    .filter(Boolean);
}

/** The labels and assignees a new issue asked for that its tracker did not keep. */
export function namesLeftOut(issue: NewIssue, row: IssueRow): string[] {
  const kept = (names: string[]) => new Set(names.map((name) => name.toLowerCase()));
  const labels = kept(row.labels.map((label) => label.name));
  const assignees = kept(row.assignees);
  return [
    ...issue.labels.filter((name) => !labels.has(name.toLowerCase())),
    ...issue.assignees.filter((name) => !assignees.has(name.toLowerCase())),
  ];
}

/** Stable identity used to tell whether this issue is linked to the thread. */
export function issueKey(scope: IssueScope, id: string): string {
  if (scope.tracker === "forge") {
    return `forge:${scope.repo.base_url}:${scope.repo.owner}/${scope.repo.repo}#${id}`;
  }
  if (scope.tracker === "jira") return `jira:${scope.site}:${id}`;
  return `linear:${id}`;
}

export function issueStateLabel(state: ForgeIssueState): string {
  return state === "closed" ? i18n.t("issues:state.closed") : i18n.t("issues:state.open");
}

export function relativeIssueAge(iso: string | null): string {
  if (!iso) return "";
  const then = new Date(iso).getTime();
  if (!Number.isFinite(then)) return "";
  const now = Date.now();
  const elapsed = Math.max(0, now - then);
  if (elapsed < 60_000) return i18n.t("issues:age.now");
  // Older than a month reads better as the date, in the active language.
  if (elapsed >= 30 * 86_400_000) {
    return formatDateTime(then, { year: "numeric", month: "numeric", day: "numeric" });
  }
  // Written out for a sentence ("3 hours ago", "3 時間前"), not a column's "3h".
  return formatRelativeTime(then, now);
}

/**
 * Filters the page offers, in the order the brief names them. The page names
 * each one through `issues:filters.<key>`.
 */
export const ISSUE_FILTERS: ForgeIssueFilter[] = [
  "open",
  "closed",
  "assigned",
  "created",
  "mentioning",
];

/** The daemon's error message, or the raw string, stated plainly. */
export function issueError(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** One group per tracker account, in account order. */
export function groupLabel(
  kind: TrackerKind,
  account: ForgeAccount | LinearAccount | JiraAccount,
): string {
  if (kind === "jira") {
    const { site } = account as JiraAccount;
    return `Jira · ${site.replace(/^https:\/\//, "")}`;
  }
  if (kind === "linear") {
    const linear = account as LinearAccount;
    return `Linear · ${linear.name}`;
  }
  const forge = account as ForgeAccount;
  return `${forgeLabel(forge.forge)} · ${forge.username ?? forge.base_url}`;
}

/** A Linear team as a place to file an issue. */
export function linearTeamLabel(team: LinearProjectTeam): string {
  return `Linear · ${team.team_name}`;
}

/** A tracker key that never collides between a forge, Linear and Jira. */
export function trackerKey(kind: TrackerKind, accountId: string): string {
  return `${kind}:${accountId}`;
}

const NO_ISSUE_CAPABILITIES: ForgeIssueCapabilities = {
  read: false,
  write: false,
  comments: false,
  labels: false,
  assignees: false,
  close_reason: false,
  search: false,
  assigned_filter: false,
  created_filter: false,
  mentioning_filter: false,
  linked_pull_requests: false,
  create: false,
};

/** What the daemon says this connection's issue tracker can do. */
export function issueCapabilitiesFor(
  kind: "forge" | "linear",
  account: ForgeAccount | LinearAccount | undefined,
  entries: ForgeCapabilityEntry[],
  linear: ForgeCapabilities | null | undefined = null,
): ForgeIssueCapabilities {
  if (kind === "linear") {
    // Linear never appears in the forge list; its capabilities arrive in
    // their own field so older clients keep reading a forge-only list.
    return linear?.issues ?? NO_ISSUE_CAPABILITIES;
  }
  if (!account) return NO_ISSUE_CAPABILITIES;
  const forge = (account as ForgeAccount).forge;
  return (
    entries.find((entry) => entry.forge === forge)?.capabilities.issues ?? NO_ISSUE_CAPABILITIES
  );
}
