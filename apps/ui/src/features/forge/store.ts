import { OPEN_PR_TIMEOUT_MS } from "@/features/git-actions/store";
import type {
  ClientRequest,
  ForgeAccount,
  ForgeActionBlock,
  ForgeAgentTarget,
  ForgeArtifactChunk,
  ForgeArtifactContents,
  ForgeArtifacts,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeChecks,
  ForgeChecksState,
  ForgeComment,
  ForgeCommentPage,
  ForgeCommits,
  ForgeDeviceFlow,
  ForgeDeviceFlowStatus,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgeHandoff,
  ForgeKind,
  ForgeLifecycleMergeMethod,
  ForgeMergeable,
  ForgeMergeMethod,
  ForgePrAction,
  ForgePrActionOutcome,
  ForgePrActions,
  ForgePrChoiceKind,
  ForgePrChoices,
  ForgePrFilter,
  ForgePrLifecycle,
  ForgePrLifecycleAction,
  ForgePrNotice,
  ForgePrReviewTools,
  ForgePrStack,
  ForgePrState,
  ForgePrSummary,
  ForgePrWrite,
  ForgePrWritten,
  ForgePullRequest,
  ForgeRemote,
  ForgeRepoInfo,
  ForgeRepoRef,
  ForgeReviewComment,
  ForgeReviewState,
  ForgeReviewThread,
  ForgeStackOutcome,
  ForgeStackPin,
  GitTarget,
  PrLinkedThread,
  ResponseBody,
  ThreadPullRequest,
} from "@/gen";
import { formatNumber, i18n } from "@/lib/i18n";

/**
 * Typed forge requests for the PR surfaces.
 *
 * The daemon owns every forge call; the UI only names a repo, a filter and a
 * PR number. Keeping the wire details here means the pages never branch on a
 * response tag and the optimistic helpers stay testable without a socket.
 */
export type ForgeRequest = (
  request: ClientRequest,
  options?: { timeoutMs?: number },
) => Promise<ResponseBody>;

/** Each is several forge requests, and a merge can take the forge a while. */
export const PR_ACTION_TIMEOUT_MS = 90_000;
/** Finding a stack can take several pages of open pull requests. */
const PR_STACK_TIMEOUT_MS = 60_000;
/** Longer than the daemon's budget for each, so its answer always arrives. */
const RESTACK_TIMEOUT_MS = 360_000;
const MERGE_STACK_TIMEOUT_MS = 480_000;

/**
 * How long a discussion change may take. GitLab takes every line comment of a
 * review in a request of its own, and the daemon paces itself.
 */
const PR_WRITE_TIMEOUT_MS = 180_000;

/** Opening an artifact downloads it to the daemon first. */
const ARTIFACT_TIMEOUT_MS = 150_000;

/** One CI artifact, by the commit of the pull request it was listed under. */
export type PrArtifactRef = {
  repo: ForgeRepoRef;
  number: number;
  /** The account it was listed with, which also opens and reads it. */
  accountId: string | null;
  revision: string;
  artifactId: string;
};

export type ForgeAccounts = {
  accounts: ForgeAccount[];
  capabilities: ForgeCapabilityEntry[];
  /** Linear's issue capabilities; absent on a daemon built before the field. */
  linear: ForgeCapabilities | null;
};

export class ForgeApi {
  constructor(private readonly request: ForgeRequest) {}

  private async call<K extends ResponseBody["type"]>(
    request: ClientRequest,
    type: K,
    options?: { timeoutMs?: number },
  ): Promise<Extract<ResponseBody, { type: K }>> {
    const response = options ? await this.request(request, options) : await this.request(request);
    if (response.type !== type) {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`expected ${type}, got ${response.type}`);
    }
    return response as Extract<ResponseBody, { type: K }>;
  }

  async accounts(): Promise<ForgeAccounts> {
    const response = await this.call({ type: "forge_list_accounts" }, "forge_accounts");
    return {
      accounts: response.accounts,
      capabilities: response.capabilities,
      linear: response.linear ?? null,
    };
  }

  async detectRepo(workspace: string): Promise<ForgeRemote[]> {
    const response = await this.call({ type: "forge_detect_repo", workspace }, "forge_repos");
    return response.repos;
  }

  async listPrs(
    repo: ForgeRepoRef,
    filter: ForgePrFilter,
    page = 1,
    accountId: string | null = null,
  ): Promise<{ prs: ForgePullRequest["summary"][]; page: number; hasMore: boolean }> {
    const response = await this.call(
      { type: "forge_list_prs", account_id: accountId, repo, filter, page },
      "forge_prs",
    );
    return { prs: response.prs, page: response.page, hasMore: response.has_more };
  }

  /** The forge's default branch for `repo` and, for a fork, its parent. */
  async repoInfo(repo: ForgeRepoRef, accountId: string | null = null): Promise<ForgeRepoInfo> {
    const response = await this.call(
      { type: "forge_repo_info", account_id: accountId, repo },
      "forge_repo_info",
    );
    return response.info;
  }

  async getPr(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ForgePullRequest> {
    const response = await this.call(
      { type: "forge_get_pr", account_id: accountId, repo, number },
      "forge_pr",
    );
    return response.pr;
  }

  async getDiff(
    repo: ForgeRepoRef,
    number: number,
    page = 1,
    perPage: number | null = null,
    accountId: string | null = null,
  ): Promise<ForgeDiffPage> {
    const response = await this.call(
      {
        type: "forge_get_pr_diff",
        account_id: accountId,
        repo,
        number,
        page,
        per_page: perPage,
      },
      "forge_diff",
    );
    return response.diff;
  }

  async comments(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ForgeCommentPage> {
    const response = await this.call(
      { type: "forge_list_pr_comments", account_id: accountId, repo, number },
      "forge_comments",
    );
    return response.page;
  }

  async checks(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ForgeChecks> {
    const response = await this.call(
      { type: "forge_list_checks", account_id: accountId, repo, number },
      "forge_checks",
    );
    return response.checks;
  }

  async commits(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ForgeCommits> {
    const response = await this.call(
      { type: "forge_list_pr_commits", account_id: accountId, repo, number },
      "forge_commits",
    );
    return response.commits;
  }

  /** What the account can do on the pull request now, and why not. */
  async prActions(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ForgePrActions> {
    const response = await this.call(
      { type: "forge_pr_actions", account_id: accountId, repo, number },
      "forge_pr_actions",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.actions;
  }

  /** Takes one action, only while the head is still `headSha`. */
  async actOnPr(
    repo: ForgeRepoRef,
    number: number,
    headSha: string,
    action: ForgePrAction,
    accountId: string | null = null,
  ): Promise<{ pr: ForgePullRequest | null; notice: ForgePrNotice | null }> {
    const response = await this.call(
      { type: "forge_act_on_pr", account_id: accountId, repo, number, head_sha: headSha, action },
      "forge_pr_acted",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return { pr: response.pr, notice: response.notice ?? null };
  }

  /**
   * Re-runs the failed checks of `head`, the commit they were shown for; the
   * answer is the refreshed checks snapshot. Null for a daemon that cannot be
   * told one (`rerunAction`): it re-runs the newest commit's.
   */
  async rerunChecks(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
    head: string | null = null,
  ): Promise<ForgeChecks> {
    const response = await this.call(
      {
        type: "forge_rerun_checks",
        account_id: accountId,
        repo,
        number,
        ...(head === null ? {} : { expected_head: head }),
      },
      "forge_checks",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.checks;
  }

  /** What `accountId` can do to the PR now, freshly read from the forge. */
  async prLifecycle(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
  ): Promise<ForgePrLifecycle> {
    const response = await this.call(
      { type: "forge_get_pr_lifecycle", account_id: accountId, repo, number },
      "forge_pr_lifecycle",
    );
    return response.lifecycle;
  }

  /** Performs one lifecycle action, decided from the commit `expectedHead`. */
  async applyPrLifecycle(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
    expectedHead: string,
    action: ForgePrLifecycleAction,
  ): Promise<ForgePrActionOutcome> {
    const response = await this.call(
      {
        type: "forge_apply_pr_lifecycle",
        account_id: accountId,
        repo,
        number,
        expected_head: expectedHead,
        action,
      },
      "forge_pr_lifecycle_applied",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.outcome;
  }

  /** The stack of dependent pull requests around one of them. */
  async prStack(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
  ): Promise<ForgePrStack> {
    const response = await this.call(
      { type: "forge_get_pr_stack", account_id: accountId, repo, number },
      "forge_pr_stack",
      { timeoutMs: PR_STACK_TIMEOUT_MS },
    );
    return response.stack;
  }

  /** Rebases every layer `pins` names, which must be the whole stack. */
  async restackPrs(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
    baseBranch: string,
    pins: ForgeStackPin[],
  ): Promise<ForgeStackOutcome> {
    const response = await this.call(
      {
        type: "forge_restack_prs",
        account_id: accountId,
        repo,
        number,
        base_branch: baseBranch,
        pins,
      },
      "forge_pr_stack_changed",
      { timeoutMs: RESTACK_TIMEOUT_MS },
    );
    return response.outcome;
  }

  /** Merges the layers `pins` names, bottom first. */
  async mergePrStack(
    repo: ForgeRepoRef,
    accountId: string | null,
    baseBranch: string,
    pins: ForgeStackPin[],
    method: ForgeLifecycleMergeMethod,
  ): Promise<ForgeStackOutcome> {
    const response = await this.call(
      {
        type: "forge_merge_pr_stack",
        account_id: accountId,
        repo,
        base_branch: baseBranch,
        pins,
        method,
      },
      "forge_pr_stack_changed",
      { timeoutMs: MERGE_STACK_TIMEOUT_MS },
    );
    return response.outcome;
  }

  /** What `accountId` can do to the PR's discussion now. */
  async prReviewTools(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
  ): Promise<ForgePrReviewTools> {
    const response = await this.call(
      { type: "forge_get_pr_review_tools", account_id: accountId, repo, number },
      "forge_pr_review_tools",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.tools;
  }

  /** The reviewers or labels the PR can get. */
  async prChoices(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
    kind: ForgePrChoiceKind,
    query: string,
  ): Promise<ForgePrChoices> {
    const response = await this.call(
      { type: "forge_list_pr_choices", account_id: accountId, repo, number, kind, query },
      "forge_pr_choices",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.choices;
  }

  /** Makes one change to the PR's discussion. */
  async writePr(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
    write: ForgePrWrite,
  ): Promise<ForgePrWritten> {
    const response = await this.call(
      { type: "forge_write_pr", account_id: accountId, repo, number, write },
      "forge_pr_written",
      { timeoutMs: PR_WRITE_TIMEOUT_MS },
    );
    return response.written;
  }

  /** The CI artifacts of one commit of a pull request, its head without one. */
  async prArtifacts(
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null,
    revision: string | null,
  ): Promise<ForgeArtifacts> {
    const response = await this.call(
      { type: "forge_list_pr_artifacts", account_id: accountId, repo, number, revision },
      "forge_pr_artifacts",
      { timeoutMs: ARTIFACT_TIMEOUT_MS },
    );
    return response.artifacts;
  }

  /** The files in one artifact. */
  async openPrArtifact(artifact: PrArtifactRef): Promise<ForgeArtifactContents> {
    const { repo, number, accountId, revision, artifactId } = artifact;
    const response = await this.call(
      {
        type: "forge_open_pr_artifact",
        account_id: accountId,
        repo,
        number,
        revision,
        artifact_id: artifactId,
      },
      "forge_pr_artifact_contents",
      { timeoutMs: ARTIFACT_TIMEOUT_MS },
    );
    return response.contents;
  }

  /** The part of one file in an artifact that starts at `offset`. */
  async readPrArtifact(
    artifact: PrArtifactRef,
    path: string,
    offset: number,
  ): Promise<ForgeArtifactChunk> {
    const { repo, number, accountId, revision, artifactId } = artifact;
    const response = await this.call(
      {
        type: "forge_read_pr_artifact",
        account_id: accountId,
        repo,
        number,
        revision,
        artifact_id: artifactId,
        path,
        offset,
      },
      "forge_pr_artifact_chunk",
      { timeoutMs: ARTIFACT_TIMEOUT_MS },
    );
    return response.chunk;
  }

  async reply(
    repo: ForgeRepoRef,
    number: number,
    threadId: string | null,
    commentId: string,
    body: string,
    accountId: string | null = null,
  ): Promise<ForgeReviewComment> {
    const response = await this.call(
      {
        type: "forge_reply",
        account_id: accountId,
        repo,
        number,
        thread_id: threadId,
        comment_id: commentId,
        body,
      },
      "forge_review_comment_posted",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.comment;
  }

  async comment(
    repo: ForgeRepoRef,
    number: number,
    body: string,
    accountId: string | null = null,
  ): Promise<ForgeComment> {
    const response = await this.call(
      { type: "forge_comment", account_id: accountId, repo, number, body },
      "forge_comment_posted",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.comment;
  }

  async openPr(
    threadId: string,
    repo: ForgeRepoRef | null,
    title: string,
    body: string,
    base: string,
    draft = false,
    expect: GitTarget | null = null,
  ): Promise<ForgePullRequest> {
    // The daemon pushes the branch before it asks the forge, so this waits as
    // long as a push may take rather than timing out while the work continues.
    const response = await this.call(
      {
        type: "forge_open_pr",
        thread_id: threadId,
        repo,
        title,
        body,
        base,
        draft,
        ...(expect ? { expect } : {}),
      },
      "forge_pr_opened",
      { timeoutMs: OPEN_PR_TIMEOUT_MS },
    );
    return response.pr;
  }

  async handToAgent(
    repo: ForgeRepoRef,
    number: number,
    threadId: string | null,
    target: ForgeAgentTarget | null,
    accountId: string | null = null,
    /** Hands over this one conversation; the whole pull request when null. */
    reviewThreadId: string | null = null,
  ): Promise<ForgeHandoff> {
    const response = await this.call(
      {
        type: "forge_hand_pr_to_agent",
        account_id: accountId,
        repo,
        number,
        thread_id: threadId,
        target,
        ...(reviewThreadId ? { review_thread_id: reviewThreadId } : {}),
      },
      "forge_handoff",
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    return response.handoff;
  }

  async addAccount(
    forge: ForgeKind,
    baseUrl: string,
    token: string,
    username: string | null = null,
    repository: ForgeRepoRef | null = null,
  ): Promise<ForgeAccount> {
    const response = await this.call(
      {
        type: "forge_add_account",
        forge,
        base_url: baseUrl,
        token,
        username,
        source: "pat",
        // A repository-scoped Bitbucket access token cannot read `/user`; the
        // daemon validates it against this detected repository instead.
        repository,
      },
      "forge_account",
    );
    return response.account;
  }

  async removeAccount(accountId: string): Promise<void> {
    await this.call({ type: "forge_remove_account", account_id: accountId }, "ack");
  }

  async importCli(forge: ForgeKind, baseUrl: string | null): Promise<ForgeAccount> {
    const response = await this.call(
      { type: "forge_import_cli", forge, base_url: baseUrl },
      "forge_account",
    );
    return response.account;
  }

  async startDeviceFlow(baseUrl: string | null): Promise<ForgeDeviceFlow> {
    const response = await this.call(
      { type: "forge_device_flow_start", base_url: baseUrl },
      "forge_device_flow",
    );
    return response.flow;
  }

  async pollDeviceFlow(flowId: string): Promise<ForgeDeviceFlowStatus> {
    const response = await this.call(
      { type: "forge_device_flow_poll", flow_id: flowId },
      "forge_device_flow_status",
    );
    return response.status;
  }

  async threadPullRequests(threadId: string): Promise<ThreadPullRequest[]> {
    const response = await this.call(
      { type: "list_thread_pull_requests", thread_id: threadId },
      "thread_pull_requests",
    );
    return response.pulls;
  }

  async prThreads(repo: ForgeRepoRef, number: number): Promise<PrLinkedThread[]> {
    const response = await this.call({ type: "list_pr_threads", repo, number }, "pr_threads");
    return response.threads;
  }

  async linkPullRequest(
    threadId: string,
    repo: ForgeRepoRef,
    number: number,
    accountId: string | null = null,
  ): Promise<ThreadPullRequest> {
    const response = await this.call(
      { type: "link_pull_request", thread_id: threadId, account_id: accountId, repo, number },
      "thread_pull_request",
    );
    return response.pull;
  }

  async unlinkPullRequest(threadId: string, repo: ForgeRepoRef, number: number): Promise<void> {
    await this.call({ type: "unlink_pull_request", thread_id: threadId, repo, number }, "ack");
  }

  async watchPullRequest(threadId: string, repo: ForgeRepoRef, number: number): Promise<void> {
    await this.call({ type: "watch_pull_request", thread_id: threadId, repo, number }, "ack");
  }

  async unwatchPullRequest(threadId: string, repo: ForgeRepoRef, number: number): Promise<void> {
    await this.call({ type: "unwatch_pull_request", thread_id: threadId, repo, number }, "ack");
  }
}

/** Appends an optimistic comment unless its id is already present. */
export function appendComment<T extends { comment_id: string }>(items: T[], item: T): T[] {
  return items.some((candidate) => candidate.comment_id === item.comment_id)
    ? items
    : [...items, item];
}

/** Removes a failed optimistic comment, or every copy of one id. */
export function removeComment<T extends { comment_id: string }>(
  items: T[],
  commentId: string,
): T[] {
  return items.filter((candidate) => candidate.comment_id !== commentId);
}

/** Adds one diff page without duplicating a file already loaded. */
export function mergeDiffPages(existing: ForgeFileDiff[], page: ForgeDiffPage): ForgeFileDiff[] {
  const seen = new Set(existing.map((file) => file.path));
  return [...existing, ...page.files.filter((file) => !seen.has(file.path))];
}

/**
 * Whether two account base URLs name the same forge account.
 *
 * Mirrors the daemon's `base_urls_match`: trailing slashes and host case are
 * ignored, and an Azure DevOps legacy organization is the same account with or
 * without the historical `DefaultCollection` segment
 * (`https://acme.visualstudio.com` ≡
 * `https://acme.visualstudio.com/DefaultCollection`). Without this, a checkout
 * using the alias would not find its account and Open PR stays disabled.
 */
export function baseUrlsMatch(forge: ForgeKind, a: string, b: string): boolean {
  return normalizeBaseUrl(forge, a).toLowerCase() === normalizeBaseUrl(forge, b).toLowerCase();
}

function normalizeBaseUrl(forge: ForgeKind, value: string): string {
  const trimmed = value.trim().replace(/\/+$/, "");
  if (forge !== "azure_devops") return trimmed;
  const suffix = "/defaultcollection";
  if (!trimmed.toLowerCase().endsWith(suffix)) return trimmed;
  const base = trimmed.slice(0, -suffix.length);
  try {
    if (new URL(base).hostname.toLowerCase().endsWith(".visualstudio.com")) return base;
  } catch {
    // Not a URL: compare it exactly rather than guessing at an alias.
  }
  return trimmed;
}

/**
 * Every account that can read `repo`.
 *
 * More than one means the person must choose: two accounts on the same host
 * are both valid credentials, and the daemon refuses to guess when neither is
 * named.
 */
export function accountsForRepo(accounts: ForgeAccount[], repo: ForgeRepoRef): ForgeAccount[] {
  return accounts.filter(
    (account) =>
      account.forge === repo.forge && baseUrlsMatch(account.forge, account.base_url, repo.base_url),
  );
}

/** What an account is called where the person tells several apart. */
export function accountName(account: ForgeAccount): string {
  return account.username ?? account.display_name ?? account.account_id;
}

export function forgeLabel(forge: ForgeKind): string {
  switch (forge) {
    case "github":
      return "GitHub";
    case "gitlab":
      return "GitLab";
    case "gitea":
      return "Gitea";
    case "forgejo":
      return "Forgejo";
    case "bitbucket":
      return "Bitbucket Cloud";
    case "azure_devops":
      return "Azure DevOps";
    case "bitbucket_data_center":
      return "Bitbucket Data Center";
    case "gitcafe":
      return "GitCafe";
    case "cursor_origin":
      return "Cursor Origin";
    case "tanstack_source":
      return "TanStack Source";
  }
}

export function stateLabel(state: ForgePrState): {
  label: string;
  tone: "ok" | "warn" | "danger" | "";
} {
  switch (state) {
    case "open":
      return { label: i18n.t("pullRequests:state.open"), tone: "ok" };
    case "draft":
      return { label: i18n.t("pullRequests:state.draft"), tone: "" };
    case "merged":
      return { label: i18n.t("pullRequests:state.merged"), tone: "ok" };
    case "closed":
      return { label: i18n.t("pullRequests:state.closed"), tone: "danger" };
  }
}

export function checksLabel(state: ForgeChecksState, passed: number, total: number): string {
  switch (state) {
    case "passing":
      return i18n.t("pullRequests:checksState.passing", {
        passed: formatNumber(passed),
        total: formatNumber(total),
      });
    case "failing":
      return i18n.t("pullRequests:checksState.failing", { count: total - passed });
    case "pending":
      return i18n.t("pullRequests:checksState.pending");
    case "unknown":
      return i18n.t("pullRequests:checksState.unknown");
  }
}

/**
 * A list row's check state, without per-check counts.
 *
 * The list endpoint only reports the aggregate, so saying "0 of 0 checks
 * passed" would be a lie; `null` means the row says nothing.
 */
export function summaryChecksLabel(state: ForgeChecksState): string | null {
  switch (state) {
    case "passing":
      return i18n.t("pullRequests:summaryChecks.passing");
    case "failing":
      return i18n.t("pullRequests:summaryChecks.failing");
    case "pending":
      return i18n.t("pullRequests:summaryChecks.pending");
    case "unknown":
      return null;
  }
}

/**
 * How the reviews stand together, `unknown` when the forge did not give them
 * all: an approval may have been taken back, or be among the missing ones. A
 * request for changes that was read is one either way.
 */
export function reviewVerdict(
  pr: Pick<ForgePrSummary, "review" | "reviews_incomplete">,
): ForgeReviewState | "unknown" {
  return pr.reviews_incomplete && pr.review !== "changes_requested" ? "unknown" : pr.review;
}

/**
 * The list row's review chip, or `null` when there is nothing to say.
 *
 * `pending` says nothing: it is also what a row carries when the list cannot
 * tell how the review stands.
 */
export function reviewChip(state: ForgeReviewState | "unknown"): {
  label: string;
  tone: "ok" | "warn" | "";
} | null {
  switch (state) {
    case "changes_requested":
      return { label: i18n.t("pullRequests:reviewChip.changes_requested"), tone: "warn" };
    case "approved":
      return { label: i18n.t("pullRequests:reviewChip.approved"), tone: "ok" };
    case "commented":
      return { label: i18n.t("pullRequests:reviewChip.commented"), tone: "" };
    case "unknown":
      return { label: i18n.t("pullRequests:reviewChip.unknown"), tone: "" };
    case "pending":
    case "dismissed":
      return null;
  }
}

/** The mergeability line for the detail header. */
export function mergeableLabel(state: ForgeMergeable): {
  label: string;
  tone: "ok" | "warn" | "danger" | "";
} | null {
  switch (state) {
    case "mergeable":
      return { label: i18n.t("pullRequests:mergeable.mergeable"), tone: "ok" };
    case "conflicting":
      return { label: i18n.t("pullRequests:mergeable.conflicting"), tone: "danger" };
    case "unknown":
      return null;
  }
}

export type PatchRow = {
  kind: "hunk" | "add" | "del" | "context";
  text: string;
  oldLine: number | null;
  newLine: number | null;
};

/**
 * A forgiving unified-patch parser for the provider's `patch` string.
 *
 * Forges disagree about the envelope (some include `diff --git`, some start at
 * the hunk); only the hunk headers, signs and content matter to the view.
 */
export function parsePatch(patch: string | null): PatchRow[] {
  if (!patch) return [];
  const rows: PatchRow[] = [];
  let oldLine = 0;
  let newLine = 0;
  // Inside a hunk `--- x` is a deleted line that reads `-- x` (an SQL or Lua
  // comment), and `+++ x` an added `++ x`: never a file header.
  let inHunk = false;
  for (const line of patch.split("\n")) {
    if (line.startsWith("@@")) {
      inHunk = true;
      const match = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
      oldLine = Number(match?.[1] ?? 0);
      newLine = Number(match?.[2] ?? 0);
      rows.push({ kind: "hunk", text: line, oldLine: null, newLine: null });
      continue;
    }
    if (line.startsWith("diff --git")) {
      inHunk = false;
      continue;
    }
    if (
      line.startsWith("index ") ||
      (!inHunk && (line.startsWith("--- ") || line.startsWith("+++ "))) ||
      line.startsWith("new file") ||
      line.startsWith("deleted file") ||
      line.startsWith("similarity index") ||
      line.startsWith("rename ")
    ) {
      continue;
    }
    if (line.startsWith("+")) {
      rows.push({ kind: "add", text: line.slice(1), oldLine: null, newLine: newLine++ });
    } else if (line.startsWith("-")) {
      rows.push({ kind: "del", text: line.slice(1), oldLine: oldLine++, newLine: null });
    } else if (line.startsWith(" ")) {
      rows.push({ kind: "context", text: line.slice(1), oldLine: oldLine++, newLine: newLine++ });
    } else if (line === "\\ No newline at end of file") {
    } else if (line !== "") {
      rows.push({ kind: "context", text: line, oldLine: oldLine++, newLine: newLine++ });
    }
  }
  return rows;
}

/** Finds the inline thread anchored to a file and line, when one exists. */
export function threadForLine(
  threads: ForgeReviewThread[],
  path: string,
  line: number | null,
): ForgeReviewThread | undefined {
  return threads.find((thread) => thread.path === path && (line === null || thread.line === line));
}

/** What the "Re-run failed" action should do for one checks snapshot. */
export type RerunAction =
  | { kind: "ready"; head: string | null }
  | { kind: "nothing"; reason: string }
  | { kind: "unsupported"; reason: string };

/**
 * The daemon says whether the forge can re-run checks and why not; this only
 * adds "there is nothing failed to re-run".
 */
export function rerunAction(checks: ForgeChecks): RerunAction {
  if (!checks.rerun.supported) {
    return {
      kind: "unsupported",
      // The daemon's reason is shown as sent; only the fallback is ours.
      reason: checks.rerun.reason ?? i18n.t("pullRequests:rerun.unsupported"),
    };
  }
  if (checks.failed === 0) {
    return { kind: "nothing", reason: i18n.t("pullRequests:rerun.nothing") };
  }
  // Without `at_head` the forge picks the commit itself, and the page says so.
  return { kind: "ready", head: checks.rerun.at_head ? checks.head_sha : null };
}

/** Separate same-named runs and commit statuses, even when neither has a log URL. */
export function keyedChecks(checks: ForgeChecks["checks"]) {
  const counts = new Map<string, number>();
  return checks.map((check) => {
    const id = JSON.stringify([check.name, check.details_url]);
    const occurrence = counts.get(id) ?? 0;
    counts.set(id, occurrence + 1);
    return { check, key: `${id}:${occurrence}` };
  });
}

/** The check "View log" opens: the first failing one with a link, else any link. */
export function logCheck(checks: ForgeChecks): ForgeChecks["checks"][number] | null {
  const linked = checks.checks.filter((check) => check.details_url);
  return linked.find((check) => check.status === "failure") ?? linked[0] ?? null;
}

/**
 * The faint "required" mark after a check name, or `null` when unknown or
 * optional. A required check the forge has not reported yet (the daemon lists
 * it as queued so the PR never reads as passing early) says so.
 */
export function requiredMark(check: ForgeChecks["checks"][number]): string | null {
  if (check.expected === true) return i18n.t("pullRequests:requiredExpected");
  return check.required === true ? i18n.t("pullRequests:required") : null;
}

/** A merge method as the button that uses it says it. */
export function mergeMethodLabel(method: ForgeMergeMethod): string {
  return i18n.t(`pullRequests:actions.method.${method}`);
}

/** Why an action is unavailable, or `null` when there is nothing to say. */
export function blockReason(
  block: ForgeActionBlock | null,
  words: { forge: string; base: string },
): string | null {
  if (block === null || block === "not_applicable") return null;
  return i18n.t(`pullRequests:actions.block.${block}`, words);
}

/**
 * What stands between a pull request and its merge. "The rules are not met"
 * is all some forges say; the loaded checks can name the usual reason.
 */
export function mergeBlock(
  actions: ForgePrActions,
  checks: ForgeChecks | null,
): ForgeActionBlock | null {
  const block = actions.merge.block;
  const waiting = checks?.checks.some(
    (check) => check.required === true && !["success", "neutral", "skipped"].includes(check.status),
  );
  return block === "rules" && waiting ? "required_checks" : block;
}

/** First 7 characters of a commit id, the way forges abbreviate it. */
export function shortSha(sha: string): string {
  return sha.slice(0, 7);
}

/** The browser URL of a repository, as each forge writes it. */
function repoWebUrl(repo: ForgeRepoRef): string {
  const root = repo.base_url.replace(/\/$/, "");
  switch (repo.forge) {
    case "azure_devops":
      return `${root}/${repo.owner}/_git/${repo.repo}`;
    case "bitbucket_data_center":
      // A personal project's key is `~` and the person's name.
      return repo.owner.startsWith("~")
        ? `${root}/users/${repo.owner.slice(1)}/repos/${repo.repo}`
        : `${root}/projects/${repo.owner}/repos/${repo.repo}`;
    case "tanstack_source":
      return `${root}/@${repo.owner}/${repo.repo}`;
    default:
      return `${root}/${repo.owner}/${repo.repo}`;
  }
}

/** The browser URL of one pull request or merge request. */
export function prWebUrl(repo: ForgeRepoRef, number: number): string {
  const base = repoWebUrl(repo);
  switch (repo.forge) {
    case "github":
    case "gitcafe":
    case "cursor_origin":
    case "tanstack_source":
      return `${base}/pull/${number}`;
    case "gitlab":
      return `${base}/-/merge_requests/${number}`;
    case "gitea":
    case "forgejo":
      return `${base}/pulls/${number}`;
    case "bitbucket":
    case "bitbucket_data_center":
      return `${base}/pull-requests/${number}`;
    case "azure_devops":
      return `${base}/pullrequest/${number}`;
  }
}

/** A pull request named by a pasted URL. */
export type LinkedPullReference = { repo: ForgeRepoRef; number: number };

function publicForgeForHost(host: string): ForgeKind | null {
  if (host === "bitbucket.org") return "bitbucket";
  if (host === "dev.azure.com" || host.endsWith(".visualstudio.com")) return "azure_devops";
  switch (host) {
    case "github.com":
      return "github";
    case "gitlab.com":
      return "gitlab";
    case "gitea.com":
      return "gitea";
    case "codeberg.org":
      return "forgejo";
    case "git.cafe":
    case "staging.git.cafe":
      return "gitcafe";
    case "source.tanstack.com":
      return "tanstack_source";
    default:
      return null;
  }
}

/**
 * The workspace repository a URL belongs to, when its host is already known.
 *
 * Azure DevOps needs the organization path to match as well, because every
 * organization shares `dev.azure.com`. Bitbucket Data Center needs the port
 * and the path its server is mounted below, which can hold something else.
 */
function detectedRepo(known: ForgeRepoRef[], url: URL, host: string): ForgeRepoRef | undefined {
  return known.find((repo) => {
    try {
      const base = new URL(repo.base_url);
      if (base.hostname.toLowerCase() !== host) return false;
      if (repo.forge === "bitbucket_data_center" && base.host !== url.host) return false;
      if (repo.forge !== "azure_devops" && repo.forge !== "bitbucket_data_center") return true;
      const prefix = base.pathname.replace(/\/$/, "").toLowerCase();
      return prefix === "" || url.pathname.toLowerCase().startsWith(`${prefix}/`);
    } catch {
      return false;
    }
  });
}

/** `cursor.com/codebase/<owner>/<repo>/pull/<number>`. */
function parseCursorOriginUrl(url: URL): LinkedPullReference | null {
  const [section, owner, repo, page, id] = url.pathname
    .split("/")
    .filter(Boolean)
    .map(decodeURIComponent);
  const number = Number(id);
  if (section !== "codebase" || page !== "pull" || !owner || !repo) return null;
  if (!Number.isInteger(number) || number <= 0) return null;
  return {
    repo: { forge: "cursor_origin", base_url: "https://cursor.com/codebase", owner, repo },
    number,
  };
}

/**
 * Parses a forge pull request URL.
 *
 * Public hosts are recognised without configuration. A custom host works when
 * the workspace's detected repository names it, so an ssh alias or a
 * self-hosted forge is never guessed. Unknown hosts return `null` rather than
 * pointing a link at the wrong server.
 */
export function parsePullRequestUrl(
  value: string,
  known: ForgeRepoRef[] = [],
): LinkedPullReference | null {
  let url: URL;
  try {
    url = new URL(value.trim());
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;

  const host = url.hostname.toLowerCase();
  // Origin's pages live below cursor.com, which has every other page as well.
  if (host === "cursor.com" || host === "www.cursor.com") return parseCursorOriginUrl(url);
  const origin = `${url.protocol}//${url.host}`;
  const detected = detectedRepo(known, url, host);
  const forge = detected?.forge ?? publicForgeForHost(host);
  if (!forge) return null;

  const segments = url.pathname.split("/").filter(Boolean).map(decodeURIComponent);
  const baseUrl = (detected?.base_url ?? origin).replace(/\/$/, "");

  if (forge === "bitbucket_data_center") {
    const mount = new URL(baseUrl).pathname.split("/").filter(Boolean).length;
    const [section, owner, repos, repo, page, id] = segments.slice(mount);
    const number = Number(id);
    if ((section !== "projects" && section !== "users") || repos !== "repos") return null;
    if (!owner || !repo || page !== "pull-requests") return null;
    if (!Number.isInteger(number) || number <= 0) return null;
    const project = section === "users" ? `~${owner}` : owner.toUpperCase();
    return { repo: { forge, base_url: baseUrl, owner: project, repo }, number };
  }

  if (forge === "azure_devops") {
    const git = segments.indexOf("_git");
    if (git < 1 || segments[git + 2] !== "pullrequest") return null;
    const repo = segments[git + 1];
    const owner = segments[git - 1];
    const number = Number(segments[git + 3]);
    if (!owner || !repo || !Number.isInteger(number) || number <= 0) return null;
    const organization = segments.slice(0, git - 1).join("/");
    const base = detected ? baseUrl : organization ? `${origin}/${organization}` : origin;
    return { repo: { forge, base_url: base, owner, repo }, number };
  }

  // GitCafe used to write `/pulls/<number>` and still redirects it.
  if (forge === "gitcafe" && segments[2] === "pulls") segments[2] = "pull";
  if (forge === "tanstack_source") {
    segments[0] = segments[0]?.replace(/^@/, "") ?? "";
    // A private pull request's page belongs to the repository, not to the
    // companion that holds its branch.
    segments[1] = segments[1]?.replace(/\.private$/, "") ?? "";
  }

  const marker =
    forge === "gitlab"
      ? "merge_requests"
      : forge === "github" || forge === "gitcafe" || forge === "tanstack_source"
        ? "pull"
        : forge === "bitbucket"
          ? "pull-requests"
          : "pulls";
  const index = segments.indexOf(marker);
  if (index < 2) return null;

  if (forge === "gitlab") {
    if (segments[index - 1] !== "-" || index < 3) return null;
    const owner = segments.slice(0, index - 2).join("/");
    const repo = segments[index - 2];
    const number = Number(segments[index + 1]);
    if (!owner || !repo || !Number.isInteger(number) || number <= 0) return null;
    return { repo: { forge, base_url: baseUrl, owner, repo }, number };
  }

  if (index !== 2) return null;
  const [owner, repo] = segments;
  const number = Number(segments[index + 1]);
  if (!owner || !repo || !Number.isInteger(number) || number <= 0) return null;
  return { repo: { forge, base_url: baseUrl, owner, repo }, number };
}

/** `#7 Open` for a linked PR, or `#7` when the last read failed. */
export function linkedPullLabel(pull: ThreadPullRequest): string {
  if (!pull.summary) return `#${pull.number}`;
  return `#${pull.number} ${stateLabel(pull.summary.state).label}`;
}

/** A badge tone: only a closed PR earns colour; open and merged stay quiet. */
export function linkedPullTone(pull: ThreadPullRequest): string {
  switch (pull.summary?.state) {
    case "closed":
      return "danger";
    case "merged":
      return "ok";
    default:
      return "";
  }
}
