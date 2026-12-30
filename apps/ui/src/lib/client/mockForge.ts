import type {
  ClientRequest,
  ForgeAccount,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeChecks,
  ForgeComment,
  ForgeCommentPage,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgeFileStatus,
  ForgeHandoff,
  ForgeIssue,
  ForgeIssueComment,
  ForgeIssueCommentPage,
  ForgeIssueSummary,
  ForgeIssueUpdate,
  ForgeKind,
  ForgePrFilter,
  ForgePrSummary,
  ForgePullRequest,
  ForgeRepoRef,
  ForgeReview,
  ForgeReviewComment,
  ForgeReviewThread,
  IssueScope,
  PrLinkedThread,
  ProtoError,
  ResponseBody,
  SavedIssueFilter,
  ThreadId,
  ThreadIssue,
  ThreadPullRequest,
} from "@/gen";
import { MockPrActions } from "./mockPrActions";
import { mockPrArtifacts } from "./mockPrArtifacts";
import { MockPrDiscussion } from "./mockPrDiscussion";
import { MockPrStacks } from "./mockPrStacks";

type MockHooks = {
  ok: (body: ResponseBody) => void;
  err: (code: ProtoError["code"], message: string, hint: string | null) => void;
  later: (ms: number, fn: () => void) => void;
  transient: (event: import("@/gen").Event) => void;
  /** The dev harness's thread title, for the PR page's reverse lookup. */
  threadTitle?: (threadId: string) => string | null;
};

const REPO: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "rein",
  repo: "api",
};

const now = (offsetMs = 0) => new Date(Date.now() + offsetMs).toISOString();

const CAPABILITIES: ForgeCapabilityEntry[] = [
  {
    forge: "github",
    capabilities: {
      device_flow: true,
      review_threads: true,
      resolve_threads: true,
      nested_replies: true,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: true,
      graphql: true,
      rerun_checks: true,
      conditional_poll: true,
      pull_request_actions: true,
      pull_request_review: true,
      pull_request_artifacts: true,
      issues: {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        close_reason: true,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: true,
        linked_pull_requests: true,
        create: true,
      },
    },
  },
  {
    forge: "gitlab",
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: true,
      nested_replies: true,
      inline_review_comments: true,
      checks: false,
      pipelines: true,
      diff_pagination: true,
      graphql: false,
      rerun_checks: true,
      conditional_poll: false,
      pull_request_actions: true,
      pull_request_review: true,
      pull_request_artifacts: true,
      issues: {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        close_reason: false,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: false,
        linked_pull_requests: true,
        create: true,
      },
    },
  },
  {
    forge: "gitea",
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: true,
      nested_replies: false,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: false,
      graphql: false,
      rerun_checks: false,
      conditional_poll: false,
      pull_request_actions: true,
      pull_request_review: true,
      issues: {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        close_reason: false,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: true,
        linked_pull_requests: false,
        create: true,
      },
    },
  },
  {
    forge: "forgejo",
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: true,
      nested_replies: false,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: false,
      graphql: false,
      rerun_checks: false,
      conditional_poll: false,
      pull_request_actions: true,
      pull_request_review: true,
      issues: {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        close_reason: false,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: true,
        linked_pull_requests: false,
        create: true,
      },
    },
  },
  {
    forge: "bitbucket",
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: false,
      nested_replies: true,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: false,
      graphql: false,
      rerun_checks: false,
      conditional_poll: false,
      issues: {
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
      },
    },
  },
  {
    forge: "azure_devops",
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: false,
      nested_replies: true,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: false,
      graphql: false,
      rerun_checks: false,
      conditional_poll: false,
      issues: {
        read: true,
        write: true,
        comments: true,
        labels: true,
        assignees: true,
        close_reason: false,
        search: true,
        assigned_filter: true,
        created_filter: true,
        mentioning_filter: false,
        linked_pull_requests: true,
        create: true,
      },
    },
  },
  // The mock daemon has the TanStack Source beta off, as a real one does
  // unless its operator turns it on.
  ...(["bitbucket_data_center", "gitcafe", "cursor_origin"] as const).map((forge) => ({
    forge,
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: false,
      nested_replies: true,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: forge !== "bitbucket_data_center",
      graphql: false,
      rerun_checks: false,
      conditional_poll: false,
      issues: {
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
      },
    },
  })),
];

/** How each CLI import looks once connected. */
const CLI_IMPORTS: Partial<Record<ForgeKind, Pick<ForgeAccount, "base_url" | "source">>> = {
  github: { base_url: "https://github.com", source: "gh_cli" },
  gitlab: { base_url: "https://gitlab.com", source: "glab_cli" },
  gitcafe: { base_url: "https://git.cafe", source: "cafe_cli" },
  cursor_origin: { base_url: "https://cursor.com/codebase", source: "origin_cli" },
  tanstack_source: { base_url: "https://source.tanstack.com", source: "src_cli" },
};

/// Linear is not a forge: its capabilities travel in their own field.
const LINEAR_CAPABILITIES: ForgeCapabilities = {
  device_flow: false,
  review_threads: false,
  resolve_threads: false,
  nested_replies: false,
  inline_review_comments: false,
  checks: false,
  pipelines: false,
  diff_pagination: false,
  graphql: true,
  rerun_checks: false,
  conditional_poll: false,
  issues: {
    read: true,
    write: false,
    comments: true,
    labels: false,
    assignees: false,
    close_reason: false,
    search: true,
    assigned_filter: true,
    created_filter: true,
    mentioning_filter: false,
    linked_pull_requests: true,
    create: true,
  },
};

const ISSUE_SUMMARY: ForgeIssueSummary = {
  repo: REPO,
  number: 41,
  title: "Login loop on Safari",
  state: "open",
  author: "mara-k",
  labels: [{ name: "bug", color: "d73a4a" }],
  assignees: [{ login: "you", name: "You" }],
  comment_count: 1,
  updated_at: now(-20 * 60_000),
  web_url: "https://github.com/rein/api/issues/41",
};

const ISSUE_COMMENTS: ForgeIssueComment[] = [
  {
    comment_id: "ic_41_1",
    author: "mara-k",
    body: "Only reproduces when the session cookie is third-party.",
    created_at: now(-30 * 60_000),
    updated_at: null,
    web_url: null,
  },
];

const SUMMARIES: ForgePrSummary[] = [
  {
    repo: REPO,
    number: 482,
    title: "Fix flaky auth test",
    state: "open",
    author: "you",
    head_branch: "rein/fix-flaky-auth",
    base_branch: "main",
    head_sha: "9f2c1a4d7e3b5c60718293a4b5c6d7e8f9012345",
    updated_at: now(-12 * 60_000),
    web_url: "https://github.com/rein/api/pull/482",
    checks: "failing",
    review: "changes_requested",
    draft: false,
  },
  {
    repo: REPO,
    number: 479,
    title: "Relay retry with backoff",
    state: "open",
    author: "you",
    head_branch: "rein/relay-backoff",
    base_branch: "main",
    head_sha: "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d",
    updated_at: now(-40 * 60_000),
    web_url: "https://github.com/rein/api/pull/479",
    checks: "pending",
    review: "pending",
    draft: false,
  },
  // #478 builds on #477, which builds on #476: the demo's stack.
  {
    repo: REPO,
    number: 478,
    title: "Block duplicate packages in CI",
    state: "open",
    author: "mara-k",
    head_branch: "mara/block-duplicates",
    base_branch: "mara/drop-unused-deps",
    head_sha: "7c8d9e0f1a2b3c4d5e6f708192a3b4c5d6e7f809",
    updated_at: now(-90 * 60_000),
    web_url: "https://github.com/rein/api/pull/478",
    checks: "passing",
    review: "pending",
    draft: false,
  },
  {
    repo: REPO,
    number: 477,
    title: "Drop unused dependencies",
    state: "open",
    author: "mara-k",
    head_branch: "mara/drop-unused-deps",
    base_branch: "mara/audit-deps",
    head_sha: "3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e",
    updated_at: now(-120 * 60_000),
    web_url: "https://github.com/rein/api/pull/477",
    checks: "passing",
    review: "pending",
    draft: false,
  },
  {
    repo: REPO,
    number: 476,
    title: "Audit dependency tree",
    state: "open",
    author: "mara-k",
    head_branch: "mara/audit-deps",
    base_branch: "main",
    head_sha: "5e6f7a8b9c0d1e2f3a4b5c6d7e8f901a2b3c4d5e",
    updated_at: now(-3 * 3_600_000),
    web_url: "https://github.com/rein/api/pull/476",
    checks: "passing",
    review: "pending",
    draft: false,
  },
];

/** Layers opened before the branch below them moved on, so a restack has work to do. */
const BEHIND = [478];

const FILE_DIFFS: ForgeFileDiff[] = [
  {
    path: "tests/setup.ts",
    previous_path: null,
    status: "modified" as ForgeFileStatus,
    additions: 4,
    deletions: 1,
    patch: [
      '@@ -7,7 +7,10 @@ import { afterAll, beforeAll, vi } from "vitest";',
      ' import { closePool, createPool } from "../src/db/pool";',
      " ",
      "-const pool = createPool();",
      "+// The clock is installed before the pool opens so the first query cannot",
      "+// race the fake timer on slower CI runners.",
      '+const clock = vi.useFakeTimers({ now: new Date("2026-01-01T00:00:00Z") });',
      "+const pool = createPool({ now: () => clock.now() });",
      " ",
      " beforeAll(async () => {",
      "   await pool.migrate();",
      "@@ -20,6 +23,7 @@ beforeAll(async () => {",
      " afterAll(async () => {",
      "+  await closePool(pool);",
      "   vi.useRealTimers();",
      " });",
    ].join("\n"),
    binary: false,
    truncated: false,
  },
  {
    path: "src/auth/session.test.ts",
    previous_path: null,
    status: "modified" as ForgeFileStatus,
    additions: 12,
    deletions: 2,
    patch: [
      '@@ -38,9 +38,19 @@ describe("verifySession", () => {',
      '   it("expires at the boundary", async () => {',
      "-    await clock.tick(30_000);",
      "+    await vi.advanceTimersByTimeAsync(30_000);",
      '     await expect(verifySession(token)).rejects.toThrow("expired");',
      "   });",
      "+",
      '+  it("does not expire one millisecond early", async () => {',
      "+    await vi.advanceTimersByTimeAsync(29_999);",
      "+    await expect(verifySession(token)).resolves.toBeTruthy();",
      "+  });",
      "+",
      '+  it("uses the injected clock", () => {',
      "+    expect(pool.now()).toBe(0);",
      "+  });",
      " });",
    ].join("\n"),
    binary: false,
    truncated: false,
  },
  {
    path: "src/db/pool.ts",
    previous_path: null,
    status: "modified" as ForgeFileStatus,
    additions: 6,
    deletions: 4,
    patch: [
      "@@ -22,10 +22,12 @@ type PoolOptions = {",
      "   size?: number;",
      "+  now?: () => number;",
      " };",
      " ",
      "-export function createPool(): Pool {",
      "-  const openedAt = Date.now();",
      "+export function createPool(options: PoolOptions = {}): Pool {",
      "+  const clock = options.now ?? Date.now;",
      "+  const openedAt = clock();",
      "   return new Pool({",
    ].join("\n"),
    binary: false,
    truncated: false,
  },
];

const GENERAL_COMMENTS: Record<number, ForgeComment[]> = {
  482: [
    {
      comment_id: "c_482_1",
      author: "mara-k",
      body: "The pool is never closed, so the e2e job leaks a connection per file. Close it in `afterAll` and the e2e check should go green.",
      created_at: now(-24 * 60_000),
      updated_at: null,
      web_url: null,
    },
    {
      comment_id: "c_482_2",
      author: "you",
      body: "That was it. The pool now closes in `afterAll` and the clock is installed before it opens.",
      created_at: now(-10 * 60_000),
      updated_at: null,
      web_url: null,
    },
  ],
  479: [],
  476: [],
};

const THREADS: Record<number, ForgeReviewThread[]> = {
  482: [
    {
      thread_id: "rt_482_1",
      path: "tests/setup.ts",
      line: 10,
      side: "right",
      resolved: false,
      outdated: false,
      comments: [
        {
          comment_id: "rc_482_1",
          thread_id: "rt_482_1",
          author: "mara-k",
          body: "This pool is never closed, so the e2e job leaks a connection per file. Close it in `afterAll`.",
          created_at: now(-26 * 60_000),
          updated_at: null,
          web_url: null,
          path: "tests/setup.ts",
          line: 10,
          side: "right",
          in_reply_to: null,
        },
      ],
    },
    {
      thread_id: "rt_482_2",
      path: "src/auth/session.test.ts",
      line: 42,
      side: "right",
      resolved: true,
      outdated: false,
      comments: [
        {
          comment_id: "rc_482_2",
          thread_id: "rt_482_2",
          author: "tyler-o",
          body: "Nice — the boundary test now moves the clock explicitly instead of reading `Date.now()`.",
          created_at: now(-60 * 60_000),
          updated_at: null,
          web_url: null,
          path: "src/auth/session.test.ts",
          line: 42,
          side: "right",
          in_reply_to: null,
        },
      ],
    },
  ],
  479: [],
  476: [],
};

const REVIEWS: Record<number, ForgeReview[]> = {
  482: [
    {
      author: "mara-k",
      state: "changes_requested",
      submitted_at: now(-22 * 60_000),
      body: "One blocking comment on the leaked pool.",
    },
    { author: "tyler-o", state: "pending", submitted_at: null, body: null },
  ],
  479: [{ author: "mara-k", state: "approved", submitted_at: now(-30 * 60_000), body: null }],
  476: [],
};

function checksFor(repo: ForgeRepoRef, summary: ForgePrSummary): ForgeChecks {
  const failing = summary.number === 482;
  const pending = summary.number === 479;
  const checks: {
    name: string;
    status: "success" | "failure" | "in_progress" | "queued";
    duration: number | null;
    expected?: boolean;
  }[] = [
    { name: "build", status: "success" as const, duration: 72_000 },
    { name: "unit", status: "success" as const, duration: 124_000 },
    { name: "lint", status: "success" as const, duration: 18_000 },
    { name: "typecheck", status: "success" as const, duration: 41_000 },
    {
      name: "e2e",
      status: failing
        ? ("failure" as const)
        : pending
          ? ("in_progress" as const)
          : ("success" as const),
      duration: pending ? null : 42_000,
    },
    // Branch protection names a check the forge has not reported yet: the
    // daemon lists it as queued and expected until it runs.
    ...(pending
      ? [{ name: "deploy-preview", status: "queued" as const, duration: null, expected: true }]
      : []),
  ];
  const passed = checks.filter((check) => check.status === "success").length;
  return {
    repo,
    number: summary.number,
    head_sha: summary.head_sha ?? "",
    state: failing ? "failing" : pending ? "pending" : "passing",
    total: checks.length,
    passed,
    failed: failing ? checks.length - passed : 0,
    pending: pending ? checks.length - passed : 0,
    checks: checks.map((check) => ({
      name: check.name,
      status: check.status,
      details_url: check.expected
        ? null
        : `https://github.com/${repo.owner}/${repo.repo}/actions/runs/${summary.number}`,
      description: check.status === "failure" ? "Connection leaked in afterAll" : null,
      started_at: check.expected ? null : now(-10 * 60_000),
      completed_at: check.duration === null ? null : now(-8 * 60_000),
      // The wire is JSON, so a u64 arrives as a number even though the
      // generated type says bigint. Keep the mock serializable.
      duration_ms: check.duration === null ? null : (check.duration as unknown as bigint),
      // e2e gates the merge in the mock repo; the others are advisory.
      required: check.name === "e2e" || check.name === "build" || check.expected === true,
      ...(check.expected ? { expected: true } : {}),
    })),
    rerun:
      repo.forge === "gitea" || repo.forge === "forgejo"
        ? {
            supported: false,
            reason: `${repo.forge === "gitea" ? "Gitea" : "Forgejo"} posts CI results as commit statuses and has no re-run API; re-run it in ${repo.forge === "gitea" ? "Gitea" : "Forgejo"}'s Actions tab`,
          }
        : repo.forge === "bitbucket"
          ? {
              supported: false,
              reason:
                "Bitbucket Cloud has no API to re-run build statuses; re-run the pipeline in Bitbucket",
            }
          : repo.forge === "azure_devops"
            ? {
                supported: false,
                reason:
                  "Azure DevOps can only re-queue a pipeline through the Builds API with extra scopes; re-run it in Azure Pipelines",
              }
            : repo.forge === "github" || repo.forge === "gitlab"
              ? { supported: true, reason: null, at_head: true }
              : {
                  supported: false,
                  reason: "rein cannot re-run checks on this forge yet; re-run them on its website",
                },
    updated_at: now(-60_000),
  };
}

/**
 * A forge that answers the way the real daemon does.
 *
 * It keeps account, comment and thread state so adding an account, posting a
 * reply or handing a PR to an agent behaves like the live protocol instead of
 * failing with "unsupported".
 */
export class MockForge {
  private prActions = new MockPrActions();
  private stacks = new MockPrStacks(this.prActions, SUMMARIES, BEHIND);
  private discussion = new MockPrDiscussion();
  private accounts: ForgeAccount[] = [
    {
      account_id: "acct_mock_github",
      forge: "github",
      base_url: "https://github.com",
      username: "you",
      display_name: "You",
      scopes: ["repo", "read:user"],
      source: "pat",
      created_at: now(-30 * 24 * 3_600_000),
    },
  ];

  private accountsSeq = 1;
  private commentSeq = 100;
  private openedSeq = 500;
  /** Thread → linked PRs, the same in-memory dev data the PR pages use. */
  private links = new Map<string, MockLink[]>([
    [
      "thr_a",
      [
        {
          repo: REPO,
          number: 482,
          account_id: "acct_mock_github",
          linked_at: now(-12 * 60_000),
        },
      ],
    ],
    [
      "thr_b",
      [
        {
          repo: REPO,
          number: 479,
          account_id: "acct_mock_github",
          linked_at: now(-40 * 60_000),
        },
      ],
    ],
  ]);
  /** `threadId|linkKey` for every watched link. */
  private watching = new Set<string>([`thr_a|${linkKey(REPO, 482)}`]);
  private comments = new Map<number, ForgeComment[]>(
    Object.entries(GENERAL_COMMENTS).map(([number, list]) => [Number(number), [...list]]),
  );
  /** The dev issue, kept live across edits so the Issues page behaves. */
  private issue: ForgeIssue = {
    summary: { ...ISSUE_SUMMARY },
    body: "Signing in bounces between `/#/login` and the dashboard.",
    created_at: now(-40 * 60_000),
    closed_at: null,
    close_reason: null,
    linked_pull_requests: [],
  };
  private issueFilters: SavedIssueFilter[] = [];
  private filterSeq = 0;
  private issueComments: ForgeIssueComment[] = [...ISSUE_COMMENTS];
  /**
   * Thread → issue keys, the same live link the daemon keeps in its journal.
   * The demo's main thread starts linked to the Safari login issue, so its
   * header shows a linked issue as a real one would.
   */
  private issueLinks = new Map<string, Set<string>>([
    [
      "thr_a",
      new Set([issueScopeKey({ tracker: "forge", repo: REPO }, String(ISSUE_SUMMARY.number))]),
    ],
  ]);
  private threads = new Map<number, ForgeReviewThread[]>(
    Object.entries(THREADS).map(([number, list]) => [Number(number), cloneThreads(list)]),
  );

  handle(body: { type: string }, hooks: MockHooks): boolean {
    const artifacts = mockPrArtifacts(body as ClientRequest);
    if (artifacts) {
      hooks.ok(artifacts);
      return true;
    }
    switch (body.type) {
      case "forge_list_accounts": {
        hooks.ok({
          type: "forge_accounts",
          accounts: this.accounts,
          capabilities: CAPABILITIES,
          linear: LINEAR_CAPABILITIES,
        });
        return true;
      }
      case "forge_add_account": {
        const request = body as Extract<ClientRequest, { type: "forge_add_account" }>;
        if (request.token.trim() === "") {
          hooks.err("invalid_request", "The token is empty.", "Paste a token from the forge.");
          return true;
        }
        this.accountsSeq += 1;
        const account: ForgeAccount = {
          account_id: `acct_mock_${this.accountsSeq}`,
          forge: request.forge,
          base_url: request.base_url.replace(/\/$/, ""),
          username: request.username ?? "you",
          display_name: null,
          scopes: request.forge === "github" ? ["repo"] : ["api"],
          source: request.source,
          created_at: now(),
        };
        this.accounts = [...this.accounts, account];
        hooks.ok({ type: "forge_account", account });
        return true;
      }
      case "forge_remove_account": {
        const request = body as Extract<ClientRequest, { type: "forge_remove_account" }>;
        this.accounts = this.accounts.filter(
          (account) => account.account_id !== request.account_id,
        );
        hooks.ok({ type: "ack" });
        return true;
      }
      case "forge_import_cli": {
        const request = body as Extract<ClientRequest, { type: "forge_import_cli" }>;
        const existing = this.accounts.find((account) => account.forge === request.forge);
        if (existing) {
          hooks.ok({ type: "forge_account", account: existing });
          return true;
        }
        const cli = CLI_IMPORTS[request.forge] ?? {
          base_url: "https://github.com",
          source: "gh_cli" as const,
        };
        this.accountsSeq += 1;
        const account: ForgeAccount = {
          account_id: `acct_mock_${this.accountsSeq}`,
          forge: request.forge,
          base_url: request.base_url ?? cli.base_url,
          username: "you",
          display_name: null,
          scopes: ["repo"],
          source: cli.source,
          created_at: now(),
        };
        this.accounts = [...this.accounts, account];
        hooks.ok({ type: "forge_account", account });
        return true;
      }
      case "forge_device_flow_start": {
        hooks.ok({
          type: "forge_device_flow",
          flow: {
            flow_id: "flow_mock_1",
            user_code: "7K4Q-2M9P",
            verification_uri: "https://github.com/login/device",
            expires_in: 900,
            interval: 2,
          },
        });
        return true;
      }
      case "forge_device_flow_poll": {
        const account = this.accounts[0];
        hooks.ok({
          type: "forge_device_flow_status",
          status: account
            ? { state: "complete", account }
            : { state: "denied", message: "No account was stored." },
        });
        return true;
      }
      case "forge_detect_repo": {
        hooks.ok({
          type: "forge_repos",
          repos: [{ remote: "origin", repo: REPO, url: "git@github.com:rein/api.git" }],
        });
        return true;
      }
      case "linear_list_accounts": {
        hooks.ok({ type: "linear_accounts", accounts: [] });
        return true;
      }
      case "linear_project_teams": {
        hooks.ok({ type: "linear_project_teams", teams: [] });
        return true;
      }
      case "jira_list_accounts": {
        // The dev page has no Jira account; Settings still shows its form.
        hooks.ok({
          type: "jira_accounts",
          accounts: [],
          capabilities: LINEAR_CAPABILITIES.issues,
        });
        return true;
      }
      case "jira_project_bindings": {
        hooks.ok({ type: "jira_project_bindings", bindings: [] });
        return true;
      }
      case "forge_list_issues": {
        const request = body as Extract<ClientRequest, { type: "forge_list_issues" }>;
        const open = this.issue.summary.state === "open";
        const matches =
          request.filter === "all" ? true : request.filter === "closed" ? !open : open;
        hooks.ok({
          type: "forge_issues",
          issues: matches ? [{ ...this.issue.summary, repo: request.repo }] : [],
          page: request.page,
          has_more: false,
          read_only: false,
        });
        return true;
      }
      case "forge_get_issue": {
        const request = body as Extract<ClientRequest, { type: "forge_get_issue" }>;
        hooks.ok({
          type: "forge_issue",
          issue: {
            ...this.issue,
            summary: { ...this.issue.summary, repo: request.repo },
          },
          read_only: false,
        });
        return true;
      }
      case "forge_list_issue_comments": {
        const request = body as Extract<ClientRequest, { type: "forge_list_issue_comments" }>;
        const page: ForgeIssueCommentPage = {
          repo: request.repo,
          number: request.number,
          comments: this.issueComments,
          has_more: false,
          next_cursor: null,
        };
        hooks.ok({ type: "forge_issue_comments", page });
        return true;
      }
      case "forge_comment_issue": {
        const request = body as Extract<ClientRequest, { type: "forge_comment_issue" }>;
        this.commentSeq += 1;
        const comment: ForgeIssueComment = {
          comment_id: `ic_mock_${this.commentSeq}`,
          author: "you",
          body: request.body,
          created_at: now(),
          updated_at: null,
          web_url: null,
        };
        this.issueComments = [...this.issueComments, comment];
        this.issue = {
          ...this.issue,
          summary: { ...this.issue.summary, comment_count: this.issueComments.length },
        };
        hooks.ok({ type: "forge_issue_comment_posted", comment });
        return true;
      }
      case "forge_update_issue": {
        const request = body as Extract<ClientRequest, { type: "forge_update_issue" }>;
        const update: ForgeIssueUpdate = request.update;
        const summary: ForgeIssueSummary = {
          ...this.issue.summary,
          repo: request.repo,
          title: update.title ?? this.issue.summary.title,
          labels: (update.labels ?? this.issue.summary.labels.map((label) => label.name)).map(
            (name) =>
              this.issue.summary.labels.find((label) => label.name === name) ?? {
                name,
                color: null,
              },
          ),
          assignees: (update.assignees ?? this.issue.summary.assignees.map((p) => p.login)).map(
            (login) => ({ login, name: null }),
          ),
          state: update.state ?? this.issue.summary.state,
        };
        this.issue = {
          ...this.issue,
          summary,
          body: update.body ?? this.issue.body,
          closed_at: summary.state === "closed" ? now() : null,
          close_reason: update.close_reason ?? null,
        };
        hooks.ok({ type: "forge_issue", issue: this.issue, read_only: false });
        return true;
      }
      case "forge_create_issue": {
        const request = body as Extract<ClientRequest, { type: "forge_create_issue" }>;
        const number = this.issue.summary.number + 1;
        // The demo keeps one issue, so the new one takes its place.
        this.issueComments = [];
        this.issue = {
          summary: {
            repo: request.repo,
            number,
            title: request.issue.title,
            state: "open",
            author: "you",
            labels: request.issue.labels.map((name) => ({ name, color: null })),
            assignees: request.issue.assignees.map((login) => ({ login, name: null })),
            comment_count: 0,
            updated_at: now(),
            web_url: `${request.repo.base_url}/${request.repo.owner}/${request.repo.repo}/issues/${number}`,
          },
          body: request.issue.body,
          created_at: now(),
          closed_at: null,
          close_reason: null,
          linked_pull_requests: [],
        };
        hooks.ok({ type: "forge_issue", issue: this.issue, read_only: false });
        return true;
      }
      case "list_issue_filters": {
        hooks.ok({ type: "issue_filters", filters: this.issueFilters });
        return true;
      }
      case "save_issue_filter": {
        const request = body as Extract<ClientRequest, { type: "save_issue_filter" }>;
        this.filterSeq += 1;
        const saved: SavedIssueFilter = {
          id: request.filter_id ?? `flt_mock_${this.filterSeq}`,
          name: request.name.trim(),
          filter: request.filter,
          query: request.query,
        };
        this.issueFilters = [
          ...this.issueFilters.filter((known) => known.id !== saved.id),
          saved,
        ].sort((a, b) => a.name.localeCompare(b.name));
        hooks.ok({ type: "issue_filters", filters: this.issueFilters });
        return true;
      }
      case "delete_issue_filter": {
        const request = body as Extract<ClientRequest, { type: "delete_issue_filter" }>;
        this.issueFilters = this.issueFilters.filter((known) => known.id !== request.filter_id);
        hooks.ok({ type: "issue_filters", filters: this.issueFilters });
        return true;
      }
      case "link_issue": {
        const request = body as Extract<ClientRequest, { type: "link_issue" }>;
        const key = issueScopeKey(request.scope, request.issue_id);
        const linked = this.issueLinks.get(request.thread_id) ?? new Set<string>();
        linked.add(key);
        this.issueLinks.set(request.thread_id, linked);
        hooks.ok({
          type: "thread_issue",
          issue: this.threadIssue(
            request.scope,
            request.issue_id,
            request.account_id ?? "acct_mock_github",
          ),
        });
        return true;
      }
      case "unlink_issue": {
        const request = body as Extract<ClientRequest, { type: "unlink_issue" }>;
        const linked = this.issueLinks.get(request.thread_id) ?? new Set<string>();
        linked.delete(issueScopeKey(request.scope, request.issue_id));
        this.issueLinks.set(request.thread_id, linked);
        hooks.ok({ type: "ack" });
        return true;
      }
      case "list_thread_issues": {
        const request = body as Extract<ClientRequest, { type: "list_thread_issues" }>;
        const linked = this.issueLinks.get(request.thread_id) ?? new Set<string>();
        const issues: ThreadIssue[] = [];
        for (const key of linked) {
          if (!key.startsWith("forge:")) continue;
          const number = Number(key.slice(key.lastIndexOf("#") + 1));
          issues.push(
            this.threadIssue({ tracker: "forge", repo: REPO }, String(number), "acct_mock_github"),
          );
        }
        hooks.ok({ type: "thread_issues", thread_id: request.thread_id, issues });
        return true;
      }
      case "forge_list_prs": {
        const request = body as Extract<ClientRequest, { type: "forge_list_prs" }>;
        const open = SUMMARIES.map((summary) => this.prActions.apply(summary)).filter(
          (summary) => summary.state === "open" || summary.state === "draft",
        );
        const prs = filterPrs(open, request.filter).map((summary) => ({
          ...summary,
          repo: request.repo,
          web_url: `${request.repo.base_url}/${request.repo.owner}/${request.repo.repo}/pull/${summary.number}`,
        }));
        hooks.ok({
          type: "forge_prs",
          prs,
          page: request.page,
          has_more: false,
        });
        return true;
      }
      case "forge_get_pr":
      case "forge_get_pr_review_tools":
      case "forge_list_pr_choices":
      case "forge_write_pr": {
        const request = body as Extract<
          ClientRequest,
          {
            type:
              | "forge_get_pr"
              | "forge_get_pr_review_tools"
              | "forge_list_pr_choices"
              | "forge_write_pr";
          }
        >;
        const summary =
          SUMMARIES.find((item) => item.number === request.number) ??
          (SUMMARIES[0] as ForgePrSummary);
        const pr: ForgePullRequest = {
          summary: { ...this.prActions.apply(summary), repo: request.repo },
          body: "Pins the clock in the test setup so `createPool()` no longer reads `Date.now()` at import time.\n\nAdds a regression test at the 30 s session boundary and closes the pool in `afterAll`.",
          labels: [
            { name: "tests", color: "0e8a16" },
            { name: "auth", color: "1d76db" },
          ],
          mergeable: "mergeable",
          base_sha: "2d6b74d7f8e9a0b1c2d3e4f5a6b7c8d9e0f1a2b3",
          additions: 22,
          deletions: 7,
          line_counts_known: true,
          changed_files: 3,
          changed_files_known: true,
          commits: 3,
          created_at: now(-42 * 60_000),
          reviewers: REVIEWS[request.number] ?? [],
          merge_commit_sha: null,
        };
        if (request.type === "forge_get_pr") {
          hooks.ok({ type: "forge_pr", pr: this.discussion.apply(pr) });
          return true;
        }
        if (request.type === "forge_list_pr_choices") {
          const choices = this.discussion.choices(pr.summary, request.kind, request.query);
          hooks.ok({ type: "forge_pr_choices", choices });
          return true;
        }
        const comments = this.comments.get(request.number) ?? [];
        const threads = this.threads.get(request.number) ?? [];
        this.threads.set(request.number, threads);
        if (request.type === "forge_get_pr_review_tools") {
          const tools = this.discussion.tools(pr.summary, { comments, threads });
          hooks.ok({ type: "forge_pr_review_tools", tools });
          return true;
        }
        const written = this.discussion.write(pr, { comments, threads }, request.write, now());
        if (written) hooks.ok({ type: "forge_pr_written", written });
        else hooks.err("conflict", "The pull request changed meanwhile, so nothing was sent", null);
        return true;
      }
      case "forge_get_pr_diff": {
        const request = body as Extract<ClientRequest, { type: "forge_get_pr_diff" }>;
        const page = Math.max(1, request.page);
        const perPage = Math.max(1, request.per_page ?? 2);
        const start = (page - 1) * perPage;
        const files = FILE_DIFFS.slice(start, start + perPage).map((file) => ({
          ...file,
        }));
        const diff: ForgeDiffPage = {
          repo: request.repo,
          number: request.number,
          files,
          page,
          per_page: perPage,
          has_more: start + perPage < FILE_DIFFS.length,
        };
        hooks.ok({ type: "forge_diff", diff });
        return true;
      }
      case "forge_list_pr_comments": {
        const request = body as Extract<ClientRequest, { type: "forge_list_pr_comments" }>;
        const page: ForgeCommentPage = {
          repo: request.repo,
          number: request.number,
          comments: this.comments.get(request.number) ?? [],
          threads: cloneThreads(this.threads.get(request.number) ?? []),
          reviews: REVIEWS[request.number] ?? [],
          has_more: false,
        };
        hooks.ok({ type: "forge_comments", page });
        return true;
      }
      case "forge_list_checks": {
        const request = body as Extract<ClientRequest, { type: "forge_list_checks" }>;
        const summary = this.summary(request.number) ?? (SUMMARIES[0] as ForgePrSummary);
        hooks.ok({ type: "forge_checks", checks: checksFor(request.repo, summary) });
        return true;
      }
      case "forge_list_pr_commits": {
        const request = body as Extract<ClientRequest, { type: "forge_list_pr_commits" }>;
        hooks.ok({
          type: "forge_commits",
          commits: {
            repo: request.repo,
            number: request.number,
            truncated: false,
            commits: [
              {
                sha: "5d1c0aa83e7f4b6c9d2a1e0f3b4c5d6e7f8a9b0c",
                title: "Pin the clock in the test setup",
                body: "createPool() no longer reads Date.now() at import time.",
                author: "Dev",
                author_login: "dev",
                authored_at: now(-3 * 60 * 60_000),
                web_url: `https://github.com/${request.repo.owner}/${request.repo.repo}/commit/5d1c0aa`,
              },
              {
                sha: "a93be41c07d85f62e19b3c4d5a6f7e8091b2c3d4",
                title: "Add a regression test at the 30 s session boundary",
                body: null,
                author: "Dev",
                author_login: "dev",
                authored_at: now(-2 * 60 * 60_000),
                web_url: `https://github.com/${request.repo.owner}/${request.repo.repo}/commit/a93be41`,
              },
              {
                sha: "f07e92d1a4b3c5d6e7f8091a2b3c4d5e6f708192",
                title: "Close the pool in afterAll",
                body: null,
                author: "Claude Code",
                author_login: null,
                authored_at: now(-9 * 60_000),
                web_url: `https://github.com/${request.repo.owner}/${request.repo.repo}/commit/f07e92d`,
              },
            ],
          },
        });
        return true;
      }
      case "forge_get_pr_lifecycle": {
        const request = body as Extract<ClientRequest, { type: "forge_get_pr_lifecycle" }>;
        const summary = SUMMARIES.find((item) => item.number === request.number);
        if (!summary) {
          hooks.err("not_found", `No pull request #${request.number} in the demo`, null);
          return true;
        }
        hooks.ok({
          type: "forge_pr_lifecycle",
          lifecycle: { ...this.prActions.lifecycle(summary), repo: request.repo },
        });
        return true;
      }
      case "forge_apply_pr_lifecycle": {
        const request = body as Extract<ClientRequest, { type: "forge_apply_pr_lifecycle" }>;
        const summary = SUMMARIES.find((item) => item.number === request.number);
        const outcome = summary ? this.prActions.act(summary, request.action, now()) : null;
        if (!outcome) {
          hooks.err("conflict", "The pull request does not allow this now", null);
          return true;
        }
        this.stacks.acted(request.number, outcome.action, now());
        hooks.ok({ type: "forge_pr_lifecycle_applied", outcome });
        return true;
      }
      case "forge_get_pr_stack": {
        const request = body as Extract<ClientRequest, { type: "forge_get_pr_stack" }>;
        const stack = this.stacks.read(request.repo, request.number);
        if ("code" in stack) hooks.err(stack.code, stack.message, null);
        else hooks.ok({ type: "forge_pr_stack", stack });
        return true;
      }
      case "forge_restack_prs":
      case "forge_merge_pr_stack": {
        const request = body as Extract<
          ClientRequest,
          { type: "forge_restack_prs" | "forge_merge_pr_stack" }
        >;
        const { repo, base_branch, pins } = request;
        const outcome =
          request.type === "forge_restack_prs"
            ? this.stacks.restack(repo, request.number, base_branch, pins, now())
            : this.stacks.merge(repo, base_branch, pins, request.method, now());
        if ("code" in outcome) hooks.err(outcome.code, outcome.message, null);
        else hooks.ok({ type: "forge_pr_stack_changed", outcome });
        return true;
      }
      case "forge_rerun_checks": {
        const request = body as Extract<ClientRequest, { type: "forge_rerun_checks" }>;
        const summary = this.summary(request.number) ?? (SUMMARIES[0] as ForgePrSummary);
        const checks = checksFor(request.repo, summary);
        if (!checks.rerun.supported) {
          hooks.err("unsupported", checks.rerun.reason ?? "Not supported", null);
          return true;
        }
        // As the daemon: for a commit that is not the newest any more, nothing runs.
        if (request.expected_head && request.expected_head !== checks.head_sha) {
          hooks.err("conflict", "The pull request changed meanwhile, so nothing was re-run", null);
          return true;
        }
        // The re-run flips the failing check back to running.
        const rerun = {
          ...checks,
          state: "pending" as const,
          failed: 0,
          pending: checks.failed,
          checks: checks.checks.map((check) =>
            check.status === "failure"
              ? { ...check, status: "in_progress" as const, description: null }
              : check,
          ),
        };
        hooks.ok({ type: "forge_checks", checks: rerun });
        return true;
      }
      case "forge_reply": {
        const request = body as Extract<ClientRequest, { type: "forge_reply" }>;
        this.commentSeq += 1;
        const threadId = request.thread_id ?? `rt_${request.number}`;
        const thread = (this.threads.get(request.number) ?? []).find(
          (item) => item.thread_id === threadId,
        );
        const comment: ForgeReviewComment = {
          comment_id: `rc_mock_${this.commentSeq}`,
          thread_id: thread?.thread_id ?? null,
          author: "you",
          body: request.body,
          created_at: now(),
          updated_at: null,
          web_url: null,
          path: thread?.path ?? "",
          line: thread?.line ?? null,
          side: thread?.side ?? "right",
          in_reply_to: request.comment_id,
        };
        if (thread) thread.comments = [...thread.comments, comment];
        hooks.ok({ type: "forge_review_comment_posted", comment });
        return true;
      }
      case "forge_comment": {
        const request = body as Extract<ClientRequest, { type: "forge_comment" }>;
        this.commentSeq += 1;
        const comment: ForgeComment = {
          comment_id: `c_mock_${this.commentSeq}`,
          author: "you",
          body: request.body,
          created_at: now(),
          updated_at: null,
          web_url: null,
        };
        this.comments.set(request.number, [...(this.comments.get(request.number) ?? []), comment]);
        hooks.ok({ type: "forge_comment_posted", comment });
        return true;
      }
      case "forge_open_pr": {
        const request = body as Extract<ClientRequest, { type: "forge_open_pr" }>;
        const repo = request.repo ?? REPO;
        this.openedSeq += 1;
        const summary: ForgePrSummary = {
          repo,
          number: this.openedSeq,
          title: request.title,
          state: request.draft ? "draft" : "open",
          author: "you",
          head_branch: "rein/new-branch",
          base_branch: request.base,
          head_sha: "a".repeat(40),
          updated_at: now(),
          web_url: `${repo.base_url}/${repo.owner}/${repo.repo}/pull/${this.openedSeq}`,
          checks: "pending",
          review: "pending",
          draft: request.draft,
        };
        const pr: ForgePullRequest = {
          summary,
          body: request.body,
          labels: [],
          mergeable: "unknown",
          base_sha: null,
          additions: 0,
          deletions: 0,
          line_counts_known: true,
          changed_files: 0,
          changed_files_known: true,
          commits: 1,
          created_at: now(),
          reviewers: [],
          merge_commit_sha: null,
        };
        // Like the daemon, opening a PR from a thread links it.
        const links = this.links.get(request.thread_id) ?? [];
        links.push({
          repo,
          number: pr.summary.number,
          account_id: this.accounts[0]?.account_id ?? "acct_mock_github",
          linked_at: now(),
        });
        this.links.set(request.thread_id, links);
        hooks.ok({ type: "forge_pr_opened", pr });
        return true;
      }
      case "forge_hand_pr_to_agent": {
        const request = body as Extract<ClientRequest, { type: "forge_hand_pr_to_agent" }>;
        const summary = this.summary(request.number) ?? (SUMMARIES[0] as ForgePrSummary);
        const handoff: ForgeHandoff = {
          thread_id: (request.thread_id ?? "thr_a") as ThreadId,
          turn_id: null,
          context: `Pull request #${request.number}: ${summary.title}\n\nReview the open threads and reply.`,
          pr: { ...summary, repo: request.repo },
        };
        hooks.ok({ type: "forge_handoff", handoff });
        return true;
      }
      case "list_thread_pull_requests": {
        const request = body as Extract<ClientRequest, { type: "list_thread_pull_requests" }>;
        hooks.ok({
          type: "thread_pull_requests",
          thread_id: request.thread_id,
          pulls: this.pullsFor(request.thread_id),
        });
        return true;
      }
      case "link_pull_request": {
        const request = body as Extract<ClientRequest, { type: "link_pull_request" }>;
        const summary = SUMMARIES.find((item) => item.number === request.number);
        if (!summary) {
          hooks.err(
            "not_found",
            `PR #${request.number} is not in the dev data.`,
            "Pick one of the repository's pull requests.",
          );
          return true;
        }
        const account =
          this.accounts.find((item) => item.forge === request.repo.forge) ??
          (this.accounts[0] as ForgeAccount);
        const links = this.links.get(request.thread_id) ?? [];
        if (!links.some((link) => sameLink(link.repo, request.repo, link.number, request.number))) {
          links.push({
            repo: request.repo,
            number: request.number,
            account_id: request.account_id ?? account.account_id,
            linked_at: now(),
          });
          this.links.set(request.thread_id, links);
        }
        const pull = this.pullsFor(request.thread_id).find(
          (item) => item.number === request.number,
        );
        if (pull) {
          hooks.ok({ type: "thread_pull_request", pull });
        }
        return true;
      }
      case "unlink_pull_request": {
        const request = body as Extract<ClientRequest, { type: "unlink_pull_request" }>;
        const links = (this.links.get(request.thread_id) ?? []).filter(
          (link) => !sameLink(link.repo, request.repo, link.number, request.number),
        );
        this.links.set(request.thread_id, links);
        this.watching.delete(`${request.thread_id}|${linkKey(request.repo, request.number)}`);
        hooks.ok({ type: "ack" });
        return true;
      }
      case "watch_pull_request": {
        const request = body as Extract<ClientRequest, { type: "watch_pull_request" }>;
        this.watching.add(`${request.thread_id}|${linkKey(request.repo, request.number)}`);
        hooks.ok({ type: "ack" });
        return true;
      }
      case "unwatch_pull_request": {
        const request = body as Extract<ClientRequest, { type: "unwatch_pull_request" }>;
        this.watching.delete(`${request.thread_id}|${linkKey(request.repo, request.number)}`);
        hooks.ok({ type: "ack" });
        return true;
      }
      case "list_pr_threads": {
        const request = body as Extract<ClientRequest, { type: "list_pr_threads" }>;
        const threads: PrLinkedThread[] = [];
        for (const [threadId, links] of this.links) {
          for (const link of links) {
            if (!sameLink(link.repo, request.repo, link.number, request.number)) continue;
            threads.push({
              thread_id: threadId as ThreadId,
              title: hooks.threadTitle?.(threadId) ?? threadId,
              watching: this.watching.has(`${threadId}|${linkKey(link.repo, link.number)}`),
            });
          }
        }
        hooks.ok({ type: "pr_threads", repo: request.repo, number: request.number, threads });
        return true;
      }
      default:
        return false;
    }
  }

  private threadIssue(scope: IssueScope, issueId: string, accountId: string): ThreadIssue {
    return {
      scope,
      issue_id: issueId,
      account_id: accountId,
      state:
        scope.tracker === "forge" ? { tracker: "forge", issue: { ...this.issue.summary } } : null,
      error: null,
      identifier: null,
      title: this.issue.summary.title,
      linked_at: now(),
    };
  }

  /** A demo pull request with what was done to it here. */
  private summary(number: number): ForgePrSummary | null {
    const original = SUMMARIES.find((item) => item.number === number);
    return original ? this.prActions.apply(original) : null;
  }

  private pullsFor(threadId: string): ThreadPullRequest[] {
    return (this.links.get(threadId) ?? []).map((link) => {
      const summary = this.summary(link.number);
      return {
        repo: link.repo,
        number: link.number,
        account_id: link.account_id,
        summary: summary ? { ...summary, repo: link.repo } : null,
        error: summary ? null : "This pull request is not in the dev data.",
        watching: this.watching.has(`${threadId}|${linkKey(link.repo, link.number)}`),
        watch_notice: null,
        linked_at: link.linked_at,
      };
    });
  }
}

type MockLink = {
  repo: ForgeRepoRef;
  number: number;
  account_id: string;
  linked_at: string;
};

function issueScopeKey(scope: IssueScope, issueId: string): string {
  if (scope.tracker === "forge") {
    return `forge:${scope.repo.base_url}:${scope.repo.owner}/${scope.repo.repo}#${issueId}`;
  }
  if (scope.tracker === "jira") return `jira:${scope.site}:${issueId}`;
  return `linear:${issueId}`;
}

function linkKey(repo: ForgeRepoRef, number: number): string {
  return `${repo.forge}|${repo.base_url}|${repo.owner}|${repo.repo}|${number}`;
}

function sameLink(
  left: ForgeRepoRef,
  right: ForgeRepoRef,
  leftNumber: number,
  rightNumber: number,
): boolean {
  return (
    leftNumber === rightNumber &&
    left.forge === right.forge &&
    left.base_url === right.base_url &&
    left.owner === right.owner &&
    left.repo === right.repo
  );
}

function cloneThreads(threads: ForgeReviewThread[]): ForgeReviewThread[] {
  return threads.map((thread) => ({ ...thread, comments: [...thread.comments] }));
}

/** The demo's guided review: one step per folder of the request's file list. */
export function demoGuide(prompt: string): string | null {
  const listed = prompt.split("\nChanged files:\n")[1];
  if (!prompt.startsWith("Title: ") || listed === undefined) return null;
  const folders = new Map<string, string[]>();
  for (const [, reference = "", path = ""] of listed.matchAll(/^(F\d+) \S+ \+\d+ -\d+ (.+)$/gm)) {
    const folder = path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "the project root";
    folders.set(folder, [...(folders.get(folder) ?? []), reference]);
  }
  return JSON.stringify({
    summary: "A sample guide. On your own computer, the model you choose writes it from the diff.",
    steps: [...folders].map(([folder, files]) => ({
      title: `Changes in ${folder}`,
      about: "Read these files together. Check the edge cases and whether the tests cover them.",
      files,
    })),
  });
}

function filterPrs(prs: ForgePrSummary[], filter: ForgePrFilter): ForgePrSummary[] {
  switch (filter.type) {
    case "open":
      return prs.filter((pr) => pr.state === "open" || pr.state === "draft");
    case "mine":
      return prs.filter((pr) => pr.author === "you");
    case "review_requested":
      return prs.filter((pr) => pr.number === 479 || pr.number === 476);
    case "by_branch":
      return prs.filter((pr) => pr.head_branch === filter.branch);
  }
}
