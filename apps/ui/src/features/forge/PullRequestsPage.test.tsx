// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { savePromptModel } from "@/features/text-generation/promptModel";
import type {
  ClientRequest,
  ForgeCapabilityEntry,
  ForgeChecks,
  ForgePrActions,
  ForgeRepoRef,
  ForgeReviewThread,
  GitThreadStatus,
  ResponseBody,
  ThreadSummary,
} from "@/gen";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { formDrafts } from "@/lib/sideDrafts";

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const mock = vi.hoisted(() => {
  const state = {
    focus: null as string | null,
    threads: {} as Record<string, unknown>,
    connection: { status: "ready" },
    machines: {},
    elsewhere: {},
    hosts: {},
    ui: {
      theme: "light",
      selectedThreadId: null as string | null,
      route: { kind: "inbox" } as { kind: string; surface?: string },
    },
    /** The link has no room for a read nobody asked for yet. */
    slow: false,
    listeners: [] as Array<(payload: { event: unknown }) => void>,
    readyListeners: [] as Array<(info: { reconnected: boolean }) => void>,
  };
  const checksPayload = (repo: ForgeRepoRef): ForgeChecks => ({
    repo,
    number: 7,
    head_sha: "abc123",
    state: "passing",
    total: 1,
    passed: 1,
    failed: 0,
    pending: 0,
    checks: [
      {
        name: "build",
        status: "success",
        details_url: null,
        description: null,
        started_at: null,
        completed_at: null,
        duration_ms: null,
        required: true,
      },
    ],
    rerun: { supported: false, reason: "not supported here" },
    updated_at: "2026-01-02T00:00:00Z",
  });
  const defaultRequest = async (request: ClientRequest): Promise<ResponseBody> => {
    switch (request.type) {
      case "forge_list_accounts":
        return {
          type: "forge_accounts",
          accounts: [
            {
              account_id: "acct_1",
              forge: "github",
              base_url: "https://github.com",
              username: "alice",
              display_name: "Alice Example",
              scopes: [],
              source: "pat",
              created_at: "2026-01-01T00:00:00Z",
            },
          ],
          capabilities: [],
          linear: null,
        };
      case "forge_list_prs":
        return {
          type: "forge_prs",
          page: 1,
          has_more: false,
          prs: [
            {
              repo: request.repo,
              number: 7,
              title: "Fix the widget",
              state: "open",
              author: "alice",
              head_branch: "alice/fix",
              base_branch: "main",
              head_sha: "abc123",
              updated_at: "2026-01-02T00:00:00Z",
              web_url: "https://github.com/acme/widget/pull/7",
              checks: "passing",
              review: "pending",
              draft: false,
            },
          ],
        };
      case "forge_get_pr":
        return {
          type: "forge_pr",
          pr: {
            summary: {
              repo: request.repo,
              number: 7,
              title: "Fix the widget",
              state: "open",
              author: "alice",
              head_branch: "alice/fix",
              base_branch: "main",
              head_sha: "abc123",
              updated_at: "2026-01-02T00:00:00Z",
              web_url: "https://github.com/acme/widget/pull/7",
              checks: "passing",
              review: "pending",
              draft: false,
            },
            body: "Fixes the widget.",
            labels: [],
            mergeable: "mergeable",
            base_sha: "def456",
            additions: 1,
            deletions: 1,
            changed_files: 1,
            changed_files_known: true,
            line_counts_known: true,
            commits: 1,
            created_at: "2026-01-01T00:00:00Z",
            reviewers: [],
            merge_commit_sha: null,
          },
        };
      case "forge_list_pr_comments":
        return {
          type: "forge_comments",
          page: {
            repo: request.repo,
            number: 7,
            comments: [],
            threads: [],
            reviews: [],
            has_more: false,
          },
        };
      case "forge_list_checks":
        return { type: "forge_checks", checks: checksPayload(request.repo) };
      case "forge_list_pr_commits":
        return {
          type: "forge_commits",
          commits: { repo: request.repo, number: 7, commits: [], truncated: false },
        };
      case "forge_get_pr_diff":
        throw new Error("GitHub returned HTTP 500: the diff failed");
      default:
        return { type: "ack" };
    }
  };
  const client = {
    prActions: false,
    getSnapshot: () => ({ status: "online" }),
    onSessionEnd: () => () => undefined,
    request: vi.fn(defaultRequest),
    onReady: vi.fn((listener: (info: { reconnected: boolean }) => void) => {
      state.readyListeners.push(listener);
      return () => {
        state.readyListeners = state.readyListeners.filter((entry) => entry !== listener);
      };
    }),
    onEvent: vi.fn((listener: (payload: { event: unknown }) => void) => {
      state.listeners.push(listener);
      return () => {
        state.listeners = state.listeners.filter((entry) => entry !== listener);
      };
    }),
  };
  return {
    state,
    client,
    /** The client the app has now; a sign-in or a pairing puts another in its place. */
    inUse: { client },
    defaultRequest,
    checksPayload,
    storeListeners: new Set<() => void>(),
    clientListeners: new Set<() => void>(),
  };
});

vi.mock("@/lib/store/appStore", async () => ({
  useApp: await import("react").then(({ useSyncExternalStore }) => {
    const subscribe = (listener: () => void) => {
      mock.storeListeners.add(listener);
      return () => mock.storeListeners.delete(listener);
    };
    return (selector: (state: unknown) => unknown) =>
      useSyncExternalStore(subscribe, () => selector(mock.state));
  }),
  getClient: () => mock.inUse.client,
  getState: () => mock.state,
  clientFor: () => null,
  onClientChange: (listener: () => void) => {
    mock.clientListeners.add(listener);
    return () => mock.clientListeners.delete(listener);
  },
  onMachineReady: () => () => undefined,
  limitThreadReads: () => mock.state.slow,
  connectedMachines: () => ["local"],
  resolvedTheme: () => "light",
  pushToast: vi.fn(),
  navigate: vi.fn(),
  openThread: vi.fn(),
  openNewThread: vi.fn(),
}));

vi.mock("./store", async (load) => {
  const real = await load<typeof import("./store")>();
  return { ...real, parsePatch: vi.fn(real.parsePatch) };
});

import type { ReinClient } from "@/lib/client/client";
import { deliverWorkspaceUpdate } from "@/lib/client/workspaceUpdates";
import { openNewThread, openThread, pushToast } from "@/lib/store/appStore";
import { pauseBeforeConfirming } from "@/test/twoStep";
import { forgetAccountDrafts } from "./commentDrafts";
import { PullRequestsPage } from "./PullRequestsPage";
import { prMemory, resetPrMemory } from "./pageMemory";
import { beginPrWrite, endPrWrite, prPlace, resetPrWrites } from "./prWrites";
import { reloadGuides } from "./review/guideStore";
import { prKey } from "./review/key";
import { ACCOUNTS_KEY, accountChoiceKey, parseAccountChoices } from "./route/account";
import { PR_ACTION_TIMEOUT_MS, parsePatch } from "./store";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.pullRequests);

beforeEach(() => {
  window.history.replaceState(
    {},
    "",
    `/?repo=${repo.owner}/${repo.repo}&forge=${repo.forge}&base=${encodeURIComponent(repo.base_url)}`,
  );
});

afterEach(() => {
  cleanup();
  mock.state.listeners = [];
  mock.state.readyListeners = [];
  mock.state.threads = {};
  mock.state.ui.selectedThreadId = null;
  mock.state.ui.route = { kind: "inbox" };
  mock.state.slow = false;
  mock.inUse.client = mock.client;
  resetPrMemory();
  for (const id of ["acct_1", "acct_2", "acct_3"]) forgetAccountDrafts(id);
  resetPrWrites();
  mock.client.prActions = false;
  vi.mocked(pushToast).mockClear();
  vi.mocked(openNewThread).mockClear();
  vi.mocked(openThread).mockClear();
  vi.mocked(parsePatch).mockClear();
  mock.client.request.mockReset();
  mock.client.request.mockImplementation(mock.defaultRequest);
  window.history.replaceState({}, "", "/");
});

/** Renders the list, opens #7 and waits until it was read. */
async function openPr() {
  render(<PullRequestsPage />);
  fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
  // The row already gave the title; only the pull request itself says this.
  await screen.findByText(/1 commit ·/);
}

function requestsOfType(type: string): number {
  return mock.client.request.mock.calls.filter(([request]) => request.type === type).length;
}

describe("PR list and links", () => {
  /** Lists #7 with this review state. */
  function listWithReview(review: "approved" | "pending") {
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      const body = await mock.defaultRequest(request);
      return body.type === "forge_prs"
        ? { ...body, prs: body.prs.map((pr) => ({ ...pr, review })) }
        : body;
    });
  }

  it("keeps the number on line 1 and the signals on line 2", async () => {
    listWithReview("approved");
    render(<PullRequestsPage />);
    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    expect(row.querySelector(".q-row-l1 .q-pr-num")?.textContent).toBe("#7");
    expect(row.querySelector(".q-row-l2 .q-pr-state")?.textContent).toBe("Open");
    expect(row.querySelector(".q-pr-signals .q-pr-review")?.textContent).toBe("Approved");
    expect(row.querySelector(".q-pr-signals .q-pr-checks")?.textContent).toBe("All checks passed");
  });

  it("says nothing about a review the list cannot tell", async () => {
    listWithReview("pending");
    render(<PullRequestsPage />);
    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    expect(row.querySelector(".q-pr-review")).toBeNull();
    expect(screen.queryByText("Review requested")).toBeNull();
  });

  it("refreshes from page one after Load more: no placeholder rows, no repeated page", async () => {
    const pageOf = async (request: ClientRequest, page: number, has_more: boolean) => {
      const body = (await mock.defaultRequest(request)) as Extract<
        ResponseBody,
        { type: "forge_prs" }
      >;
      return {
        ...body,
        page,
        has_more,
        prs: body.prs.map((pr) => ({ ...pr, number: page * 10, title: `PR on page ${page}` })),
      };
    };
    let hold = false;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_list_prs") return mock.defaultRequest(request);
      if (hold) return new Promise(() => undefined);
      return request.page === 1 ? pageOf(request, 1, true) : pageOf(request, 2, false);
    });
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /PR on page 1/ });
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    await screen.findByRole("button", { name: /PR on page 2/ });

    hold = true;
    fireEvent.click(screen.getByRole("button", { name: "Refresh pull requests" }));
    await act(async () => undefined);
    const lists = mock.client.request.mock.calls
      .map(([request]) => request as ClientRequest)
      .filter((request) => request.type === "forge_list_prs");
    expect(lists.at(-1)).toMatchObject({ page: 1 });
    expect(document.querySelector(".q-skel-wait")).toBeNull();
    expect(screen.getAllByRole("button", { name: /PR on page 2/ })).toHaveLength(1);
  });

  it("makes View log in the Checks tab a real link the desktop shell can open", async () => {
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_list_checks") {
        const checks = mock.checksPayload(request.repo);
        checks.checks = checks.checks.map((check) => ({
          ...check,
          details_url: "https://github.com/acme/widget/actions/runs/1",
        }));
        return { type: "forge_checks", checks };
      }
      return mock.defaultRequest(request);
    });
    await openPr();
    fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
    const logs = await screen.findAllByRole("link", { name: "View log" });
    expect(logs[0]?.getAttribute("href")).toBe("https://github.com/acme/widget/actions/runs/1");
    expect(logs[0]?.getAttribute("target")).toBe("_blank");
    const openOn = screen.getByRole("link", { name: /Open on GitHub/ });
    expect(openOn.getAttribute("href")).toBe("https://github.com/acme/widget/pull/7");
  });
});

describe("PR detail tabs", () => {
  it("keeps the header and checks when the diff fails, and names the error in Files", async () => {
    await openPr();

    // The detail loaded, so the header and the checks side column are there.
    expect(await screen.findByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
    expect(screen.getByText("1 of 1 passed")).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /Files/ }));

    // The diff error stays inside its tab; the header and checks remain.
    expect(await screen.findByText("The diff did not load")).toBeTruthy();
    expect(screen.getByText(/the diff failed/)).toBeTruthy();
    expect(screen.getByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
    expect(screen.getByText("1 of 1 passed")).toBeTruthy();
  });

  it("clears the Checks tab's error when a live update arrives", async () => {
    mock.client.request.mockImplementation(async (request) => {
      if (request.type === "forge_list_checks") {
        throw new Error("GitHub returned HTTP 500: the checks failed");
      }
      return mock.defaultRequest(request);
    });

    await openPr();
    fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
    expect(await screen.findByText("Checks did not load")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();

    act(() => {
      for (const listener of mock.state.listeners) {
        listener({
          event: {
            type: "forge_checks_updated",
            repo,
            number: 7,
            checks: mock.checksPayload(repo),
          },
        });
      }
    });

    // The pushed update is real data, so the failed load no longer stands.
    expect(screen.queryByText("Checks did not load")).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.getAllByText("build").length).toBeGreaterThan(0);
    expect(requestsOfType("forge_list_checks")).toBe(1);
  });

  it("keeps a live checks update when the older request then fails", async () => {
    // The checks request is in flight when the daemon pushes a live update.
    // Its late failure describes an older snapshot, so it must not replace the
    // fresher one with an error.
    let failChecks: ((cause: Error) => void) | null = null;
    mock.client.request.mockImplementation(async (request) => {
      if (request.type === "forge_list_checks") {
        return new Promise<ResponseBody>((_, reject) => {
          failChecks = reject;
        });
      }
      return mock.defaultRequest(request);
    });

    await openPr();
    fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
    expect((await screen.findAllByText("Loading checks…")).length).toBeGreaterThan(0);

    const live = mock.checksPayload(repo);
    live.checks = [
      {
        name: "deploy",
        status: "success",
        details_url: null,
        description: null,
        started_at: null,
        completed_at: null,
        duration_ms: null,
        required: true,
      },
    ];
    act(() => {
      for (const listener of mock.state.listeners) {
        listener({
          event: { type: "forge_checks_updated", repo, number: 7, checks: live },
        });
      }
    });
    expect(screen.getAllByText("deploy").length).toBeGreaterThan(0);

    await act(async () => {
      failChecks?.(new Error("GitHub returned HTTP 500: the checks request lost the race"));
    });

    expect(screen.queryByText("Checks did not load")).toBeNull();
    expect(screen.getAllByText("deploy").length).toBeGreaterThan(0);
    expect(screen.queryByText("build")).toBeNull();
  });

  it("keeps a live checks update when the older request then succeeds", async () => {
    // Same race, but the stale request resolves. It carries the snapshot from
    // before the push, so the live one stays on screen.
    let resolveChecks: ((body: ResponseBody) => void) | null = null;
    mock.client.request.mockImplementation(async (request) => {
      if (request.type === "forge_list_checks") {
        return new Promise<ResponseBody>((resolve) => {
          resolveChecks = resolve;
        });
      }
      return mock.defaultRequest(request);
    });

    await openPr();
    fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
    expect((await screen.findAllByText("Loading checks…")).length).toBeGreaterThan(0);

    const live = mock.checksPayload(repo);
    live.checks = [
      {
        name: "deploy",
        status: "success",
        details_url: null,
        description: null,
        started_at: null,
        completed_at: null,
        duration_ms: null,
        required: true,
      },
    ];
    act(() => {
      for (const listener of mock.state.listeners) {
        listener({
          event: { type: "forge_checks_updated", repo, number: 7, checks: live },
        });
      }
    });
    expect(screen.getAllByText("deploy").length).toBeGreaterThan(0);

    await act(async () => {
      resolveChecks?.({ type: "forge_checks", checks: mock.checksPayload(repo) });
    });

    expect(screen.getAllByText("deploy").length).toBeGreaterThan(0);
    expect(screen.queryByText("build")).toBeNull();
  });

  it("reads the checks again after a reconnect, and not on a first connect", async () => {
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(1));
    act(() => {
      for (const listener of mock.state.readyListeners) listener({ reconnected: false });
    });
    expect(requestsOfType("forge_list_checks")).toBe(1);
    act(() => {
      for (const listener of mock.state.readyListeners) listener({ reconnected: true });
    });
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(2));
    expect(requestsOfType("forge_get_pr")).toBe(1);
  });

  it("re-runs only the tab's own request on Retry and keeps the header", async () => {
    const counts = new Map<string, number>();
    let release: ((body: ResponseBody) => void) | null = null;
    mock.client.request.mockImplementation(async (request) => {
      const count = (counts.get(request.type) ?? 0) + 1;
      counts.set(request.type, count);
      if (request.type === "forge_list_pr_commits") {
        if (count === 1) throw new Error("GitHub returned HTTP 500: the commits failed");
        return new Promise<ResponseBody>((resolve) => {
          release = resolve;
        });
      }
      return mock.defaultRequest(request);
    });

    await openPr();
    fireEvent.click(screen.getByRole("tab", { name: /Commits/ }));
    expect(await screen.findByText("Commits did not load")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    // While the tab loads again, the header and the checks stay on screen, and
    // so does the error: its button says that an answer is on its way.
    await waitFor(() => expect(counts.get("forge_list_pr_commits")).toBe(2));
    expect(screen.getByText("Commits did not load")).toBeTruthy();
    expect(screen.queryByText("Loading commits…")).toBeNull();
    expect(screen.getByRole("button", { name: "Retry" }).getAttribute("aria-busy")).toBe("true");
    expect(screen.getByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
    expect(screen.getAllByText("1 of 1 passed").length).toBeGreaterThan(0);
    expect(counts.get("forge_get_pr")).toBe(1);
    expect(counts.get("forge_list_checks")).toBe(1);
    expect(counts.get("forge_list_pr_comments")).toBe(1);
    expect(counts.get("forge_get_pr_diff")).toBe(1);

    act(() => {
      release?.({
        type: "forge_commits",
        commits: { repo, number: 7, commits: [], truncated: false },
      });
    });

    expect(await screen.findByText("No commits")).toBeTruthy();
    expect(counts.get("forge_list_pr_commits")).toBe(2);
  });

  it("shows a quiet loading line in each tab while its request is in flight", async () => {
    const pending = new Set([
      "forge_list_pr_comments",
      "forge_list_checks",
      "forge_list_pr_commits",
      "forge_get_pr_diff",
    ]);
    mock.client.request.mockImplementation(async (request) => {
      if (pending.has(request.type)) return new Promise<ResponseBody>(() => undefined);
      return mock.defaultRequest(request);
    });

    await openPr();

    // Conversation: its own comment request is still running.
    expect(await screen.findByText("Loading comments…")).toBeTruthy();
    expect(screen.queryByText("Comments did not load")).toBeNull();
    // The side column says "loading" rather than "No checks reported."
    expect(screen.getAllByText("Loading checks…").length).toBeGreaterThan(0);
    expect(screen.queryByText("No checks reported.")).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: /Commits/ }));
    expect(await screen.findByText("Loading commits…")).toBeTruthy();
    expect(screen.queryByText("Commits did not load")).toBeNull();
    expect(screen.queryByText("No commits")).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
    // The tab and the hidden side column both carry the line; either is the
    // loading state, not a failed load or an empty list.
    expect(screen.getAllByText("Loading checks…").length).toBeGreaterThan(0);
    expect(screen.queryByText("Checks did not load")).toBeNull();
    expect(screen.queryByText("No checks")).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: /Files/ }));
    expect(await screen.findByText("Loading the diff…")).toBeTruthy();
    expect(screen.queryByText("The diff did not load")).toBeNull();
  });
});

const withActions: ForgeCapabilityEntry = {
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
    issues: {
      create: true,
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
    },
  },
};

describe("PR actions", () => {
  it("asks a daemon that does not announce them for nothing", async () => {
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(1));
    expect(requestsOfType("forge_get_pr_lifecycle")).toBe(0);
  });

  it("closes the PR shown and updates the header in place", async () => {
    let closed = false;
    const asked: ClientRequest[] = [];
    mock.client.request.mockImplementation(async (request) => {
      if (request.type === "forge_get_pr_lifecycle") {
        return {
          type: "forge_pr_lifecycle",
          lifecycle: {
            repo: request.repo,
            number: 7,
            head_sha: "abc123",
            actions: closed ? ["reopen"] : ["close"],
            merge_methods: [],
            default_merge_method: null,
            merge_blocked: null,
            update_methods: [],
            auto_merge: null,
            merge_queue: null,
            held_workflows: [],
          },
        };
      }
      if (request.type === "forge_apply_pr_lifecycle") {
        asked.push(request);
        closed = true;
        return {
          type: "forge_pr_lifecycle_applied",
          outcome: { action: "close", commit: null, opened: null, in_progress: false },
        };
      }
      const answer = await mock.defaultRequest(request);
      if (answer.type === "forge_accounts") answer.capabilities = [withActions];
      if (answer.type === "forge_pr" && closed) answer.pr.summary.state = "closed";
      return answer;
    });
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "More pull request actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Close pull request" }));

    expect(await screen.findByText("Closed")).toBeTruthy();
    expect(asked).toEqual([
      {
        type: "forge_apply_pr_lifecycle",
        account_id: "acct_1",
        repo,
        number: 7,
        expected_head: "abc123",
        action: { type: "close" },
      },
    ]);
    // Only the header's read ran again; the diff and commits did not change.
    expect(requestsOfType("forge_get_pr_diff")).toBe(1);
    expect(requestsOfType("forge_list_pr_commits")).toBe(1);
  });
});

describe("two accounts on one host", () => {
  const asOf = (type: string) =>
    mock.client.request.mock.calls
      .map(([request]) => request as ClientRequest)
      .filter((request) => request.type === type);
  /** The account of every request about pull requests, without repeats. */
  const accountsNamed = () => [
    ...new Set(
      mock.client.request.mock.calls.flatMap(([request]) =>
        "account_id" in request ? [request.account_id] : [],
      ),
    ),
  ];
  const choiceKey = accountChoiceKey("local", repo);
  const picker = (username: string) =>
    screen.findByRole("combobox", { name: `Account for acme/widget: ${username}` });
  /** Picks another account from the page's own chooser. */
  const pick = async (from: string, to: string) => {
    const trigger = await picker(from);
    // Radix listens for the pointer down, not the click.
    fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(trigger);
    const option = await screen.findByRole("option", { name: new RegExp(`^${to}`) });
    await act(async () => {
      fireEvent.click(option);
    });
  };
  let connected = ["acct_1", "acct_2"];

  beforeAll(() => {
    // The Select expects pointer-capture APIs jsdom lacks.
    Element.prototype.hasPointerCapture ??= () => false;
    Element.prototype.setPointerCapture ??= () => undefined;
    Element.prototype.releasePointerCapture ??= () => undefined;
  });

  beforeEach(() => {
    connected = ["acct_1", "acct_2"];
    savePromptModel("local", { harness: "claude_code", model: "haiku" });
    mock.client.request.mockImplementation(async (request) => {
      switch (request.type) {
        case "forge_list_pr_artifacts":
          return {
            type: "forge_pr_artifacts",
            artifacts: { repo, number: 7, revision: "abc123", artifacts: [], truncated: false },
          };
        case "forge_get_pr_diff":
          return {
            type: "forge_diff",
            diff: { repo, number: 7, files: [], page: 1, per_page: 30, has_more: false },
          };
        case "forge_comment":
          return {
            type: "forge_comment_posted",
            comment: {
              comment_id: "c1",
              author: "alice-work",
              body: request.body,
              created_at: "2026-01-02T00:00:00Z",
              updated_at: null,
              web_url: null,
            },
          };
        default: {
          const answer = await mock.defaultRequest(request);
          const [account] = answer.type === "forge_accounts" ? answer.accounts : [];
          if (answer.type !== "forge_accounts" || !account) return answer;
          return {
            ...answer,
            accounts: [
              account,
              { ...account, account_id: "acct_2", username: "alice-work" },
              { ...account, account_id: "acct_3", username: "alice-bot" },
            ].filter((item) => connected.includes(item.account_id)),
            capabilities: [
              {
                ...withActions,
                capabilities: {
                  ...withActions.capabilities,
                  pull_request_actions: false,
                  pull_request_artifacts: true,
                },
              },
            ],
          };
        }
      }
    });
  });
  afterEach(() => {
    savePromptModel("local", null);
    window.localStorage.removeItem(ACCOUNTS_KEY);
    reloadGuides();
  });

  it.each([null, "acct_1"])("requires a confirmed guide account with saved id %s", async (id) => {
    if (id) window.localStorage.setItem(ACCOUNTS_KEY, JSON.stringify({ [choiceKey]: id }));
    const serve = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request) => {
      const answer = await serve(request);
      if (answer.type !== "forge_accounts") return answer;
      return {
        ...answer,
        accounts: answer.accounts.map((item) => ({ ...item, base_url: "https://other.test" })),
      };
    });
    await openPr();
    fireEvent.click(await screen.findByRole("tab", { name: "Guide" }));
    expect(await screen.findByText(/confirm the account before using guides/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Write guide" })).toBeNull();
  });

  it("names the first account everywhere and says whose it is", async () => {
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(1));
    expect(screen.getByText("As alice")).toBeTruthy();
    expect(await screen.findByText("Markdown · posts to GitHub as alice")).toBeTruthy();
    for (const type of [
      "forge_list_prs",
      "forge_get_pr",
      "forge_list_pr_comments",
      "forge_list_checks",
      "forge_list_pr_commits",
    ]) {
      expect(requestsOfType(type)).toBe(1);
    }
    expect(accountsNamed()).toEqual(["acct_1"]);
  });

  it("reads and writes with the account picked, and keeps the choice", async () => {
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    mock.client.request.mockClear();
    await pick("alice", "alice-work");
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await screen.findByText("As alice-work");

    const composer = await screen.findByRole("textbox", { name: "Comment on #7" });
    fireEvent.change(composer, { target: { value: "Looks good" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(requestsOfType("forge_comment")).toBe(1));
    expect(await screen.findByText("Looks good")).toBeTruthy();
    expect(accountsNamed()).toEqual(["acct_2"]);
    expect(parseAccountChoices(window.localStorage.getItem(ACCOUNTS_KEY))).toEqual({
      [choiceKey]: "acct_2",
    });

    cleanup();
    mock.client.request.mockClear();
    render(<PullRequestsPage />);
    await picker("alice-work");
    await screen.findByRole("button", { name: /Fix the widget/ });
    expect(accountsNamed()).toEqual(["acct_2"]);
  });

  it("keeps the rows when the account in use is picked again", async () => {
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    const trigger = await picker("alice");
    fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(trigger);
    const [current] = await screen.findAllByRole("option");
    await act(async () => {
      fireEvent.click(current as HTMLElement);
    });
    // It was a pick, which is kept as any other.
    expect(parseAccountChoices(window.localStorage.getItem(ACCOUNTS_KEY))).toEqual({
      [choiceKey]: "acct_1",
    });
    expect(screen.getByRole("button", { name: /Fix the widget/ })).toBeTruthy();
  });

  it("asks for no pull requests before the accounts are known", async () => {
    let answer: () => void = () => {};
    const serve = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request) => {
      if (request.type === "forge_list_accounts") {
        await new Promise<void>((resolve) => {
          answer = resolve;
        });
      }
      return serve(request);
    });
    render(<PullRequestsPage />);
    await waitFor(() => expect(requestsOfType("forge_list_accounts")).toBe(1));
    expect(requestsOfType("forge_list_prs")).toBe(0);
    await act(async () => answer());
    await screen.findByRole("button", { name: /Fix the widget/ });
    expect(accountsNamed()).toEqual(["acct_1"]);
  });

  it("drops the rows of the account before, even when they arrive late", async () => {
    const late: Array<() => void> = [];
    const serve = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request) => {
      const answer = await serve(request);
      if (request.type !== "forge_list_prs" || answer.type !== "forge_prs") return answer;
      if (request.account_id === "acct_1") {
        await new Promise<void>((resolve) => late.push(resolve));
        return answer;
      }
      return { ...answer, prs: answer.prs.map((pr) => ({ ...pr, title: "Seen from work" })) };
    });
    render(<PullRequestsPage />);
    await waitFor(() => expect(late).toHaveLength(1));
    await pick("alice", "alice-work");
    await screen.findByRole("button", { name: /Seen from work/ });
    await act(async () => late[0]?.());
    expect(screen.queryByRole("button", { name: /Fix the widget/ })).toBeNull();
    expect(screen.getByRole("button", { name: /Seen from work/ })).toBeTruthy();
  });

  it("asks again when the chosen account is gone instead of using another", async () => {
    window.localStorage.setItem(ACCOUNTS_KEY, JSON.stringify({ [choiceKey]: "acct_2" }));
    connected = ["acct_1", "acct_3"];
    render(<PullRequestsPage />);
    expect(await screen.findByText("Choose an account for acme/widget")).toBeTruthy();
    expect(accountsNamed()).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Use alice-bot" }));
    await screen.findByRole("button", { name: /Fix the widget/ });
    expect(accountsNamed()).toEqual(["acct_3"]);
  });

  it("reads pushed checks itself, since an update names no account", async () => {
    await openPr();
    await screen.findByText("1 of 1 passed");
    const pushed = mock.checksPayload(repo);
    pushed.checks = pushed.checks.map((check) => ({ ...check, name: "someone else's" }));
    await act(async () => {
      for (const listener of mock.state.listeners) {
        listener({ event: { type: "forge_checks_updated", repo, number: 7, checks: pushed } });
      }
    });
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(2));
    expect(screen.queryByText("someone else's")).toBeNull();
    expect(accountsNamed()).toEqual(["acct_1"]);
  });

  it("shows no checks any more that the account may not read when it is told to look", async () => {
    await openPr();
    await screen.findByText("1 of 1 passed");
    const memory = prMemory(mock.client as unknown as ReinClient);
    const place = prPlace(null, "acct_1", repo, 7);
    expect(memory.detail(place)?.checks).not.toBeNull();
    const serve = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request) => {
      if (request.type !== "forge_list_checks") return serve(request);
      throw new ReinRequestError(protoError("forbidden", "no access to the checks"));
    });
    await act(async () => {
      for (const listener of mock.state.listeners) {
        listener({
          event: {
            type: "forge_checks_updated",
            repo,
            number: 7,
            checks: mock.checksPayload(repo),
          },
        });
      }
    });
    await waitFor(() => expect(screen.queryByText("1 of 1 passed")).toBeNull());
    expect(memory.detail(place)?.checks).toBeNull();
  });

  it.each(["older", "newer"])(
    "keeps the latest checks when the %s account-specific read finishes first",
    async (first) => {
      await openPr();
      fireEvent.click(screen.getByRole("tab", { name: /Checks/ }));
      await screen.findAllByText("build");
      const replies: Array<(value: ResponseBody) => void> = [];
      const serve = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
      mock.client.request.mockImplementation(async (request) => {
        if (request.type !== "forge_list_checks") return serve(request);
        return new Promise<ResponseBody>((resolve) => replies.push(resolve));
      });
      const notify = (source: ForgeRepoRef) => {
        for (const listener of mock.state.listeners) {
          listener({
            event: {
              type: "forge_checks_updated",
              repo: source,
              number: 7,
              checks: mock.checksPayload(source),
            },
          });
        }
      };
      act(() => {
        notify({ ...repo, base_url: "https://other.example.com" });
        notify(repo);
        notify(repo);
      });
      await waitFor(() => expect(replies).toHaveLength(2));
      for (const index of first === "older" ? [0, 1] : [1, 0]) {
        const checks = mock.checksPayload(repo);
        const name = index === 0 ? "old build" : "new build";
        checks.checks = checks.checks.map((check) => ({ ...check, name }));
        await act(async () => replies[index]?.({ type: "forge_checks", checks }));
      }
      expect(await screen.findAllByText("new build")).not.toHaveLength(0);
      expect(screen.queryByText("old build")).toBeNull();
      expect(accountsNamed()).toEqual(["acct_1"]);
    },
  );

  it("reads artifacts and the guide's diff with the account the page acts with", async () => {
    await openPr();
    fireEvent.click(await screen.findByRole("tab", { name: "Artifacts" }));
    // The tab's code loads on first use.
    await screen.findByText("No artifacts", undefined, { timeout: 5_000 });
    expect(asOf("forge_list_pr_artifacts")).toEqual([
      expect.objectContaining({ account_id: "acct_1" }),
    ]);

    fireEvent.click(screen.getByRole("tab", { name: "Guide" }));
    mock.client.request.mockClear();
    fireEvent.click(await screen.findByRole("button", { name: "Write guide" }));
    // Without a changed file it stops after the diff, before any model.
    expect(await screen.findByText(/This pull request has no changed files/)).toBeTruthy();
    for (const type of ["forge_get_pr", "forge_get_pr_diff"]) {
      expect(asOf(type)).toEqual([expect.objectContaining({ account_id: "acct_1" })]);
    }
  });
});

function thread(id: string, fields: Partial<ThreadSummary>): Partial<ThreadSummary> {
  return {
    thread_id: id,
    title: id,
    host: "host_1",
    harness: "claude_code",
    model: "default",
    workspace_path: "/code/widget",
    last_activity: "2026-01-02T00:00:00Z",
    ...fields,
  };
}

const other: ForgeRepoRef = { ...repo, repo: "gadget" };

/**
 * `/code/widget` is a checkout of this page's repository, `/code/gadget` of
 * another one. `extra` answers a request before the defaults do.
 */
function withThreads(
  threads: Partial<ThreadSummary>[],
  extra: (request: ClientRequest) => ResponseBody | Promise<ResponseBody> | null = () => null,
) {
  mock.state.threads = Object.fromEntries(threads.map((item) => [item.thread_id, item]));
  mock.client.request.mockImplementation(async (request: ClientRequest) => {
    const answer = extra(request);
    if (answer) return answer;
    if (request.type === "forge_detect_repo") {
      const found = request.workspace === "/code/widget" ? repo : other;
      return {
        type: "forge_repos",
        workspace: request.workspace,
        repos: [{ remote: "origin", repo: found, url: `https://github.com/acme/${found.repo}` }],
      };
    }
    if (request.type === "forge_repo_info") {
      return {
        type: "forge_repo_info",
        info: { repo: request.repo, default_branch: "trunk", parent: null },
      };
    }
    if (request.type === "git_status") {
      return { type: "git_status", status: statusOf(request.thread_id) };
    }
    return mock.defaultRequest(request);
  });
}

const HEAD = "a".repeat(40);
/** What the thread has checked out, pushed to the repository its folder is a clone of. */
function statusOf(threadId: string): GitThreadStatus {
  const { branch, workspace_path } = mock.state.threads[threadId] as ThreadSummary;
  const to = workspace_path === "/code/widget" ? repo : other;
  const none = { count: 0, paths: [], truncated: false };
  return {
    head_commit: HEAD,
    branch: branch ?? null,
    upstream: null,
    ahead: 0,
    behind: 0,
    staged: none,
    unstaged: none,
    untracked: none,
    operation: null,
    default_branch: "trunk",
    remote_count: 1,
    push_target: {
      remote: "origin",
      url: `https://github.com/acme/${to.repo}.git`,
      repo: to,
      branch: branch ?? "",
      remote_branch_exists: false,
      ahead: 0,
      behind: 0,
      default_branch: "trunk",
      ahead_of_default: 1,
    },
  };
}

function sent<K extends ClientRequest["type"]>(type: K): Extract<ClientRequest, { type: K }>[] {
  return mock.client.request.mock.calls
    .map(([request]) => request as ClientRequest)
    .filter((request) => request.type === type) as Extract<ClientRequest, { type: K }>[];
}

describe("the thread a pull request goes to", () => {
  const handoff = (threadId: string): ResponseBody => ({
    type: "forge_handoff",
    handoff: { thread_id: threadId, turn_id: null, context: "", pr: {} as never },
  });

  it("never offers a thread of another repository, even on a branch of the same name", async () => {
    withThreads([
      thread("Gadget work", { workspace_path: "/code/gadget", branch: "alice/fix" }),
      thread("Widget docs", { branch: "docs" }),
    ]);
    await openPr();
    const hand = screen.getByRole<HTMLButtonElement>("button", { name: "Hand PR to agent" });
    // The one thread here works on something else: it waits to be chosen.
    const picker = await screen.findByRole("combobox", { name: "Agent thread: Choose a thread" });
    expect(hand.disabled).toBe(true);
    fireEvent.click(picker);
    expect(await screen.findByRole("option", { name: /Widget docs/ })).toBeTruthy();
    expect(screen.queryByRole("option", { name: /Gadget work/ })).toBeNull();
  });

  it.each(["Hand PR to agent", "Hand to agent"])(
    "%s: goes to nobody when the thread changed while the button was down",
    async (name) => {
      const talk: ForgeReviewThread = {
        thread_id: "PRRT_1",
        path: "a.ts",
        line: 2,
        side: "right",
        resolved: false,
        outdated: false,
        comments: [],
      };
      let answer: () => void = () => undefined;
      const lookup = new Promise<void>((resolve) => {
        answer = resolve;
      });
      withThreads(
        [thread("On its branch", { branch: "alice/fix" }), thread("Linked", { branch: "docs" })],
        (request) => {
          switch (request.type) {
            case "list_pr_threads":
              return lookup.then(() => ({
                type: "pr_threads",
                repo,
                number: 7,
                threads: [{ thread_id: "Linked", title: "Linked", watching: false }],
              }));
            case "forge_list_pr_comments":
              return {
                type: "forge_comments",
                page: {
                  repo,
                  number: 7,
                  comments: [],
                  threads: [talk],
                  reviews: [],
                  has_more: false,
                },
              };
            case "forge_hand_pr_to_agent":
              return handoff(request.thread_id ?? "");
            default:
              return null;
          }
        },
      );
      await openPr();
      const hand = await screen.findByRole<HTMLButtonElement>("button", { name });
      await waitFor(() => expect(hand.disabled).toBe(false));
      fireEvent.pointerDown(hand);
      // The linked thread is found, and takes the place of the one on the branch.
      await act(async () => answer());
      await screen.findByRole("combobox", { name: "Agent thread: Linked" });
      fireEvent.click(hand, { detail: 1 });
      expect(requestsOfType("forge_hand_pr_to_agent")).toBe(0);
      // Pressed again, it goes to the one that is named now.
      await waitFor(() => expect(hand.disabled).toBe(false));
      fireEvent.click(hand);
      await waitFor(() => expect(sent("forge_hand_pr_to_agent")[0]?.thread_id).toBe("Linked"));
    },
  );

  it("hands it to the thread on its branch in this repository", async () => {
    withThreads(
      [
        thread("Gadget work", { workspace_path: "/code/gadget", branch: "alice/fix" }),
        thread("Widget fix", { branch: "alice/fix" }),
      ],
      (request) =>
        request.type === "forge_hand_pr_to_agent" ? handoff(request.thread_id ?? "") : null,
    );
    await openPr();
    const hand = screen.getByRole<HTMLButtonElement>("button", { name: "Hand PR to agent" });
    await waitFor(() => expect(hand.disabled).toBe(false));
    fireEvent.click(hand);
    await waitFor(() => expect(openThread).toHaveBeenCalledWith("Widget fix"));
    expect(sent("forge_hand_pr_to_agent")).toEqual([
      expect.not.objectContaining({ review_thread_id: expect.anything() }),
    ]);
  });

  it("may have reached the agent when the answer was lost, and leads to its thread", async () => {
    let cause = new ReinRequestError(clientProto("internal", "requestTimeout"));
    withThreads([thread("Widget fix", { branch: "alice/fix" })], (request) => {
      if (request.type === "forge_hand_pr_to_agent") throw cause;
      return null;
    });
    await openPr();
    const hand = screen.getByRole<HTMLButtonElement>("button", { name: "Hand PR to agent" });
    await waitFor(() => expect(hand.disabled).toBe(false));
    fireEvent.click(hand);
    await waitFor(() => expect(pushToast).toHaveBeenCalledTimes(1));
    const lost = vi.mocked(pushToast).mock.calls[0]?.[0];
    expect(lost?.title).toBe("Whether the agent has the PR is not known.");
    expect(openThread).not.toHaveBeenCalled();
    lost?.action?.onClick();
    expect(openThread).toHaveBeenCalledWith("Widget fix");

    cause = new ReinRequestError(protoError("forbidden", "not yours"));
    await waitFor(() => expect(hand.disabled).toBe(false));
    fireEvent.click(hand);
    await waitFor(() => expect(pushToast).toHaveBeenCalledTimes(2));
    expect(vi.mocked(pushToast).mock.calls[1]?.[0]).toMatchObject({
      title: "The PR was not handed to an agent.",
      description: "not yours",
    });
  });

  it("prefers the linked thread, and hands over only the conversation it was asked for", async () => {
    const conversation: ForgeReviewThread = {
      thread_id: "PRRT_1",
      path: "src/lib.rs",
      line: 12,
      side: "right",
      resolved: false,
      outdated: false,
      comments: [],
    };
    withThreads(
      [thread("Widget fix", { branch: "alice/fix" }), thread("Linked", { branch: "docs" })],
      (request) => {
        switch (request.type) {
          case "list_pr_threads":
            return {
              type: "pr_threads",
              repo,
              number: 7,
              threads: [{ thread_id: "Linked", title: "Linked", watching: false }],
            };
          case "forge_list_pr_comments":
            return {
              type: "forge_comments",
              page: {
                repo,
                number: 7,
                comments: [],
                threads: [conversation],
                reviews: [],
                has_more: false,
              },
            };
          case "forge_hand_pr_to_agent":
            return handoff(request.thread_id ?? "");
          default:
            return null;
        }
      },
    );
    await openPr();
    const hand = await screen.findByRole<HTMLButtonElement>("button", { name: "Hand to agent" });
    await waitFor(() => expect(hand.title).toBe("Send to Linked"));
    fireEvent.click(hand);
    await waitFor(() => expect(openThread).toHaveBeenCalledWith("Linked"));
    expect(sent("forge_hand_pr_to_agent")).toMatchObject([
      { thread_id: "Linked", review_thread_id: "PRRT_1" },
    ]);
  });

  it("opens a pull request only from this repository's branches, onto its default one", async () => {
    withThreads([
      thread("Gadget work", { workspace_path: "/code/gadget", branch: "feature" }),
      thread("On trunk", { branch: "trunk" }),
      thread("Older", { branch: "older", last_activity: "2026-01-01T00:00:00Z" }),
      thread("Newer", { branch: "newer" }),
    ]);
    render(<PullRequestsPage />);
    const button = () => screen.getByRole<HTMLButtonElement>("button", { name: "Open PR" });
    await waitFor(() => expect(button().matches(":disabled, [aria-disabled]")).toBe(false));
    await waitFor(() => expect(requestsOfType("forge_repo_info")).toBe(1));
    await act(async () => undefined);
    fireEvent.click(button());
    await screen.findByRole("heading", { name: "Open a pull request from newer" });
    expect(screen.getByLabelText<HTMLInputElement>("Base branch").value).toBe("trunk");

    fireEvent.click(screen.getByRole("combobox", { name: "Thread: Newer" }));
    const options = (await screen.findAllByRole("option")).map((option) => option.textContent);
    expect(options).toHaveLength(2);
    expect(options.join()).not.toMatch(/Gadget work|On trunk/);
  });

  it("offers no Open PR when only another repository has a thread branch", async () => {
    withThreads([thread("Gadget work", { workspace_path: "/code/gadget", branch: "feature" })]);
    render(<PullRequestsPage />);
    await waitFor(() => expect(requestsOfType("forge_detect_repo")).toBe(1));
    await act(async () => undefined);
    // Off, and it can still be reached to hear why.
    const open = screen.getByRole("button", { name: "Open PR" });
    expect(open.getAttribute("aria-disabled")).toBe("true");
    expect(open.getAttribute("aria-description")).toBeTruthy();
    fireEvent.click(open);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByRole("radio", { name: "This branch" })).toBeNull();
  });
});

describe("a pull request being written", () => {
  /** Where the text for one repository is kept. */
  const place = (to: ForgeRepoRef) => ["open-pr", `${to.forge}:${to.base_url}:acme/${to.repo}`];
  /** Changes what the store holds, and tells the page. */
  const change = (state: Partial<typeof mock.state>) =>
    act(() => {
      Object.assign(mock.state, state);
      for (const listener of [...mock.storeListeners]) listener();
    });
  const only = (...threads: Partial<ThreadSummary>[]) =>
    change({ threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])) });
  const opened = (number: number, to: ForgeRepoRef = repo): ResponseBody =>
    ({
      type: "forge_pr_opened",
      pr: { summary: { repo: to, number, title: "Opened", state: "open", head_branch: "a" } },
    }) as unknown as ResponseBody;
  const button = () => screen.getByRole<HTMLButtonElement>("button", { name: "Open PR" });
  const title = () => screen.getByLabelText<HTMLInputElement>("Pull request title");
  const body = () => screen.getByLabelText<HTMLTextAreaElement>("Pull request description");
  const submit = () => screen.getByRole<HTMLButtonElement>("button", { name: "Open pull request" });
  const type = (field: HTMLElement, value: string) =>
    fireEvent.change(field, { target: { value } });
  async function write(
    threads: Partial<ThreadSummary>[],
    answer?: Parameters<typeof withThreads>[1],
  ) {
    withThreads(threads, answer);
    render(<PullRequestsPage />);
    await waitFor(() => expect(button().matches(":disabled, [aria-disabled]")).toBe(false));
    await act(async () => undefined);
    fireEvent.click(button());
    await screen.findByLabelText("Pull request title");
    type(title(), "My title");
    type(body(), "My description");
    await readable();
  }
  /** The thread's checkout was read, so what would be sent is on screen. */
  const readable = () => waitFor(() => expect(submit().disabled).toBe(false));
  const a = (branch: string) => thread("A", { branch, last_activity: "2026-02-01T00:00:00Z" });
  const b = thread("B", { branch: "feat/b", last_activity: "2026-01-01T00:00:00Z" });

  afterEach(() => {
    for (const to of [repo, other]) {
      for (const { rest } of formDrafts.list(place(to))) {
        formDrafts.write([...place(to), ...rest], null);
      }
    }
    mock.state.connection = { status: "ready" };
  });

  it("stays with its thread and branch when the thread moves on, and opens nothing by itself", async () => {
    await write([a("feat/a"), b]);
    // The agent checks out another branch: the dialog never becomes B's.
    only(a("trunk"), b);
    expect(await screen.findByText(/no longer on feat\/a/)).toBeTruthy();
    expect(submit().disabled).toBe(true);
    expect(title().value).toBe("My title");
    expect(body().value).toBe("My description");

    fireEvent.click(screen.getByRole("combobox", { name: /^Thread/ }));
    fireEvent.click(await screen.findByRole("option", { name: /B/ }));
    await screen.findByRole("heading", { name: "Open a pull request from feat/b" });
    expect(title().value).toBe("My title");
    await readable();
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    expect(sent("forge_open_pr")).toMatchObject([
      { thread_id: "B", title: "My title", body: "My description" },
    ]);
  });

  it("shows the commit and where it goes, and holds the daemon to both", async () => {
    await write([a("feat/a")]);
    expect(
      screen.getByText("feat/a · aaaaaaa → origin (https://github.com/acme/widget.git)"),
    ).toBeTruthy();
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    expect(sent("forge_open_pr")[0]?.expect).toEqual({
      head_commit: HEAD,
      branch: "feat/a",
      push_remote: "origin",
      push_url: "https://github.com/acme/widget.git",
      base_repo: repo,
    });
  });

  it("sends nothing for a commit that came in behind it, until the person looks again", async () => {
    let head = HEAD;
    await write([a("feat/a")], (request) =>
      request.type === "git_status"
        ? {
            type: "git_status",
            status: { ...statusOf(request.thread_id), head_commit: head },
          }
        : null,
    );
    head = "b".repeat(40);
    await act(async () => {
      deliverWorkspaceUpdate(mock.client, {
        kind: "git_status_changed",
        workspace: "/code/widget",
      });
    });
    await screen.findByText(/another latest commit now/);
    fireEvent.click(submit());
    expect(requestsOfType("forge_open_pr")).toBe(0);
    fireEvent.click(screen.getByRole("button", { name: "Look again" }));
    await screen.findByText(/feat\/a · bbbbbbb/);
    expect(body().value).toBe("My description");
    fireEvent.click(submit());
    await waitFor(() => expect(sent("forge_open_pr")[0]?.expect?.head_commit).toBe(head));
  });

  it("leaves another thread's reading alone when the first one is refused late", async () => {
    let refuse: () => void = () => undefined;
    let answer: () => void = () => undefined;
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    const read = new Promise<void>((resolve) => {
      answer = resolve;
    });
    await write([a("feat/a"), b], (request) => {
      if (request.type === "forge_open_pr") {
        return refused.then(() => {
          throw new ReinRequestError(protoError("conflict", "changed since"));
        });
      }
      if (request.type !== "git_status" || request.thread_id !== "B") return null;
      return read.then(() => ({ type: "git_status", status: statusOf("B") }));
    });
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    fireEvent.click(screen.getByRole("combobox", { name: /^Thread/ }));
    fireEvent.click(await screen.findByRole("option", { name: /B/ }));
    await screen.findByText("Reading what would be pushed…");
    await act(async () => refuse());
    await act(async () => answer());
    // B's own answer is shown, not a reading that never ends.
    await screen.findByText(/^feat\/b · aaaaaaa/);
    await readable();
  });

  it("says what is different after an answer that got lost, and sends nothing for it", async () => {
    let head = HEAD;
    await write([a("feat/a")], (request) => {
      if (request.type === "git_status") {
        return {
          type: "git_status",
          status: { ...statusOf(request.thread_id), head_commit: head },
        };
      }
      if (request.type !== "forge_open_pr") return null;
      head = "b".repeat(40);
      // What the app's own client says when no answer comes.
      throw new ReinRequestError(clientProto("internal", "requestTimeout"));
    });
    fireEvent.click(submit());
    await screen.findByText(/another latest commit now/);
    expect(vi.mocked(pushToast).mock.calls.at(-1)?.[0]).toMatchObject({
      title: "Could not confirm the result",
      description: expect.stringContaining("may have landed"),
    });
    fireEvent.click(submit());
    expect(requestsOfType("forge_open_pr")).toBe(1);
    expect(title().value).toBe("My title");
  });

  it("explains a lock on the checkout, and never calls it another repository", async () => {
    let locked = true;
    withThreads([a("feat/a")], (request) => {
      if (request.type !== "git_status") return null;
      const status = statusOf(request.thread_id);
      const index_lock = "/code/widget/.git/index.lock";
      return { type: "git_status", status: locked ? { ...status, index_lock } : status };
    });
    render(<PullRequestsPage />);
    await waitFor(() => expect(button().matches(":disabled, [aria-disabled]")).toBe(false));
    await act(async () => undefined);
    fireEvent.click(button());
    const why = await screen.findByText(/Git status is read-only/);
    expect(why.textContent).toContain("/code/widget/.git/index.lock");
    expect(screen.queryByText(/not to this repository/)).toBeNull();
    expect(submit().disabled).toBe(true);

    locked = false;
    fireEvent.click(within(why).getByRole("button", { name: "Retry" }));
    await readable();
  });

  it("opens nothing here from a branch that is pushed to another repository", async () => {
    withThreads([a("feat/a")], (request) => {
      if (request.type !== "git_status") return null;
      const status = statusOf(request.thread_id);
      const push_target = {
        ...(status.push_target as NonNullable<GitThreadStatus["push_target"]>),
        repo: other,
        url: "https://github.com/acme/gadget.git",
      };
      return { type: "git_status", status: { ...status, push_target } };
    });
    render(<PullRequestsPage />);
    await waitFor(() => expect(button().matches(":disabled, [aria-disabled]")).toBe(false));
    await act(async () => undefined);
    fireEvent.click(button());
    await screen.findByText(/pushes to https:\/\/github\.com\/acme\/gadget\.git, not to this/);
    expect(submit().disabled).toBe(true);
  });

  it("opens as before with a daemon that names neither commit nor place", async () => {
    await write([a("feat/a")], (request) => {
      if (request.type !== "git_status") return null;
      const {
        head_commit: _head,
        push_target: _target,
        remote_count: _count,
        ...older
      } = statusOf(request.thread_id);
      return { type: "git_status", status: older };
    });
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    expect(sent("forge_open_pr")[0]).not.toHaveProperty("expect");
  });

  it("keeps the dialog and the text when no thread is left", async () => {
    await write([a("feat/a")]);
    only();
    expect(await screen.findByText(/no other thread can open/)).toBeTruthy();
    expect(body().value).toBe("My description");
    expect(submit().disabled).toBe(true);
  });

  it("is still there after a dropped connection", async () => {
    await write([a("feat/a")]);
    const answer = mock.client.request.getMockImplementation();
    mock.client.request.mockImplementation(async () => {
      throw new Error("daemon is not connected");
    });
    for (const status of ["degraded", "offline"]) {
      change({ connection: { status } });
      await act(async () => undefined);
      expect(body().value).toBe("My description");
      expect(submit().disabled).toBe(false);
    }
    if (answer) mock.client.request.mockImplementation(answer);
    change({ connection: { status: "ready" } });
    await act(async () => undefined);
    expect(title().value).toBe("My title");
  });

  it("comes back when the dialog opens again, and goes once it is open", async () => {
    let fail = true;
    await write([a("feat/a")], (request) => {
      if (request.type !== "forge_open_pr") return null;
      if (fail) throw new Error("GitHub returned HTTP 502");
      return opened(9);
    });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(button());
    expect(title().value).toBe("My title");
    expect(body().value).toBe("My description");
    await readable();
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    await waitFor(() => expect(submit().disabled).toBe(false));
    expect(body().value).toBe("My description");
    fail = false;
    fireEvent.click(submit());
    await waitFor(() => expect(formDrafts.list(place(repo))).toEqual([]));
  });

  it("belongs to its repository, and a late answer opens nothing in the next one", async () => {
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    window.history.replaceState({}, "", "/");
    await write(
      [a("feat/a"), thread("G", { workspace_path: "/code/gadget", branch: "feat/g" })],
      (request) => (request.type === "forge_open_pr" ? answered.then(() => opened(9, repo)) : null),
    );
    fireEvent.click(submit());
    await waitFor(() => expect(requestsOfType("forge_open_pr")).toBe(1));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    fireEvent.click(await screen.findByRole("combobox", { name: /^Repository/ }));
    fireEvent.click(await screen.findByRole("option", { name: /gadget/ }));
    await waitFor(() => expect(button().matches(":disabled, [aria-disabled]")).toBe(false));
    fireEvent.click(button());
    expect(title().value).toBe("G");
    expect(body().value).toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    await act(async () => answer());
    expect(requestsOfType("forge_get_pr")).toBe(0);
    expect(screen.queryByText("Opened")).toBeNull();
  });
});

describe("an unsent comment", () => {
  const box = () => screen.findByLabelText<HTMLTextAreaElement>("Comment on #7");
  const back = () => fireEvent.click(screen.getByRole("button", { name: "Pull requests" }));
  const reopen = async () => {
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    return box();
  };

  it("is posted as it was written, on Cmd/Ctrl+Enter alone", async () => {
    const posted: string[] = [];
    withThreads([], (request) => {
      if (request.type !== "forge_comment") return null;
      posted.push(request.body);
      throw new Error("GitHub returned HTTP 502");
    });
    await openPr();
    fireEvent.change(await box(), { target: { value: "    const a = 1;" } });
    for (const extra of [{ shiftKey: true }, { altKey: true }, { keyCode: 229 }]) {
      fireEvent.keyDown(await box(), { key: "Enter", ctrlKey: true, ...extra });
    }
    expect(posted).toEqual([]);
    fireEvent.keyDown(await box(), { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(posted).toEqual(["    const a = 1;"]));
  });

  it("is still there after a look at something else, and gone once posted", async () => {
    let fail = true;
    withThreads([], (request) => {
      if (request.type !== "forge_comment") return null;
      if (fail) throw new Error("GitHub returned HTTP 502");
      return {
        type: "forge_comment_posted",
        comment: {
          comment_id: "1",
          author: "alice",
          body: request.body,
          created_at: "2026-01-02T00:00:00Z",
          updated_at: null,
          web_url: null,
        },
      };
    });
    await openPr();
    fireEvent.change(await box(), { target: { value: "Half a thought" } });
    back();
    expect((await reopen()).value).toBe("Half a thought");

    // A comment the forge refused is not lost either.
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(requestsOfType("forge_comment")).toBe(1));
    await waitFor(async () => expect((await box()).value).toBe("Half a thought"));
    back();
    expect((await reopen()).value).toBe("Half a thought");

    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(requestsOfType("forge_comment")).toBe(2));
    back();
    expect((await reopen()).value).toBe("");
  });

  it.each([
    ["the comment", "posted"],
    ["the comment", "refused"],
    ["a reply", "posted"],
    ["a reply", "refused"],
  ])("what is typed while %s is on its way survives when it is %s", async (what, end) => {
    const reply = what === "a reply";
    const conversation: ForgeReviewThread = {
      thread_id: "PRRT_1",
      path: "src/lib.rs",
      line: 12,
      side: "right",
      resolved: false,
      outdated: false,
      comments: [],
    };
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    withThreads([], (request) => {
      if (request.type === "forge_list_pr_comments") {
        return {
          type: "forge_comments",
          page: {
            repo,
            number: 7,
            comments: [],
            threads: [conversation],
            reviews: [],
            has_more: false,
          },
        };
      }
      if (request.type !== "forge_comment" && request.type !== "forge_reply") return null;
      return answered.then(() => {
        if (end === "refused") throw new Error("GitHub returned HTTP 502");
        const comment = {
          comment_id: "1",
          author: "alice",
          body: request.body,
          created_at: "2026-01-02T00:00:00Z",
          updated_at: null,
          web_url: null,
        };
        return (
          reply
            ? {
                type: "forge_review_comment_posted",
                comment: {
                  ...comment,
                  thread_id: conversation.thread_id,
                  path: conversation.path,
                  line: conversation.line,
                  side: conversation.side,
                  in_reply_to: null,
                },
              }
            : { type: "forge_comment_posted", comment }
        ) as ResponseBody;
      });
    });
    await openPr();
    if (reply) fireEvent.click(await screen.findByRole("button", { name: "Reply" }));
    const field = () =>
      reply ? screen.findByLabelText<HTMLTextAreaElement>("Reply to src/lib.rs") : box();
    fireEvent.change(await field(), { target: { value: "First" } });
    fireEvent.click(screen.getByRole("button", { name: reply ? "Send reply" : "Comment" }));
    await waitFor(() => expect(requestsOfType(reply ? "forge_reply" : "forge_comment")).toBe(1));
    fireEvent.change(await field(), { target: { value: "Second" } });
    await act(async () => answer());
    const left = end === "posted" ? "Second" : "First\n\nSecond";
    await waitFor(async () => expect((await field()).value).toBe(left));
  });
});

describe("acting on a pull request", () => {
  const yes = { available: true, block: null };
  const no = (block: NonNullable<ForgePrActions["merge"]["block"]>) => ({
    available: false,
    block,
  });
  const allowed: ForgePrActions = {
    repo,
    number: 7,
    head_sha: "abc123",
    head_repo: null,
    merge_methods: ["squash", "merge"],
    merge: yes,
    approve: yes,
    request_changes: yes,
    close: yes,
    reopen: no("not_applicable"),
    mark_ready: no("not_applicable"),
    resolve_threads: yes,
    start: yes,
  };

  /** Serves `actions`, and answers every action with `acted`. */
  function serve(
    actions: ForgePrActions,
    acted: () => Promise<ResponseBody> = async () => ({ type: "forge_pr_acted", pr: null }),
  ) {
    mock.client.prActions = true;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_pr_actions") return { type: "forge_pr_actions", actions };
      if (request.type === "forge_act_on_pr") return acted();
      return mock.defaultRequest(request);
    });
  }

  const sent = () =>
    mock.client.request.mock.calls
      .map(([request]) => request)
      .filter((request) => request.type === "forge_act_on_pr");

  it("offers nothing on a daemon that cannot do it", async () => {
    await openPr();
    await screen.findByLabelText("Comment on #7");
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Work on this PR" })).toBeNull();
    expect(requestsOfType("forge_pr_actions")).toBe(0);
  });

  it("merges on the second click only, for the commit on screen", async () => {
    serve(allowed);
    await openPr();
    const first = await screen.findByRole("button", { name: "Squash and merge" });
    fireEvent.click(first);
    expect(sent()).toHaveLength(0);
    expect(screen.getByText("#7 goes into main as one commit.")).toBeTruthy();
    const confirm = screen.getByRole("button", { name: "Confirm merge" });
    // The second half of a double click is not a confirmation.
    fireEvent.click(confirm, { detail: 2 });
    expect(sent()).toHaveLength(0);
    // Nor is a second press of Enter right after the first, or a double tap.
    fireEvent.click(confirm, { detail: 0 });
    expect(sent()).toHaveLength(0);
    await pauseBeforeConfirming();
    fireEvent.click(confirm);
    await waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0]).toMatchObject({
      number: 7,
      head_sha: "abc123",
      action: { type: "merge", method: "squash" },
    });
    await waitFor(() => expect(vi.mocked(pushToast).mock.calls[0]?.[0].title).toBe("Merged #7."));
  });

  it.each([
    ["a double click", [1, 1], [1, 2]],
    ["a double tap", [1, 2], [1, 1]],
  ])("takes %s for one press, and says nothing about it", async (_what, ids, details) => {
    serve(allowed);
    await openPr();
    const merge = await screen.findByRole("button", { name: "Squash and merge" });
    ids.forEach((pointerId, at) => {
      fireEvent.pointerDown(merge, { pointerId });
      fireEvent.pointerUp(merge, { pointerId });
      fireEvent.click(merge, { detail: details[at] ?? 1 });
    });
    expect(screen.getByRole("button", { name: "Confirm merge" })).toBe(merge);
    expect(sent()).toHaveLength(0);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("says nothing when a second finger was down before it asked, and merges nothing", async () => {
    serve(allowed);
    await openPr();
    const merge = await screen.findByRole("button", { name: "Squash and merge" });
    fireEvent.pointerDown(merge, { pointerId: 1, pointerType: "touch" });
    fireEvent.pointerDown(merge, { pointerId: 2, pointerType: "touch" });
    const click = (pointerId: number) =>
      fireEvent(
        merge,
        new PointerEvent("click", {
          bubbles: true,
          cancelable: true,
          detail: 1,
          pointerId,
          pointerType: "touch",
        }),
      );
    click(1);
    expect(merge.textContent).toContain("Confirm merge");
    await pauseBeforeConfirming();
    click(2);
    expect(sent()).toHaveLength(0);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("leaves merging and closing to the side column, and the rest to the header", async () => {
    serve(allowed);
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_get_pr_lifecycle") {
        return {
          type: "forge_pr_lifecycle",
          lifecycle: {
            repo: request.repo,
            number: 7,
            head_sha: "abc123",
            actions: ["merge", "close", "convert_to_draft"],
            merge_methods: ["squash", "merge"],
            default_merge_method: "squash",
            merge_blocked: null,
            update_methods: [],
            auto_merge: null,
            merge_queue: null,
            held_workflows: [],
          },
        };
      }
      const answer = await served(request);
      if (answer.type === "forge_accounts") answer.capabilities = [withActions];
      return answer;
    });
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "More pull request actions" }));
    expect(await screen.findByRole("menuitem", { name: "Convert to draft" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Close pull request" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Choose how to merge" })).toBeNull();
    expect(sent()).toHaveLength(0);
  });

  it("takes the first click back with Cancel or Escape", async () => {
    serve(allowed);
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("button", { name: "Confirm merge" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Squash and merge" }));
    fireEvent.keyDown(screen.getByRole("button", { name: "Confirm merge" }), { key: "Escape" });
    expect(screen.queryByRole("button", { name: "Confirm merge" })).toBeNull();
    expect(sent()).toHaveLength(0);
  });

  it("says in words why something is unavailable", async () => {
    serve({
      ...allowed,
      merge: no("conflicts"),
      approve: no("own_pull_request"),
      request_changes: no("own_pull_request"),
      close: no("not_permitted"),
      resolve_threads: no("unsupported"),
      start: no("unsupported"),
    });
    await openPr();
    const merge = await screen.findByRole("button", { name: "Squash and merge" });
    expect((merge as HTMLButtonElement).disabled).toBe(true);
    const why = document.getElementById(merge.getAttribute("aria-describedby") ?? "");
    expect(why?.textContent).toBe(
      "It conflicts with main. This account may not do this in this repository.",
    );
    // Both review buttons share one reason, said once.
    expect(
      screen.getAllByText("GitHub takes no review from the person who opened a pull request."),
    ).toHaveLength(1);
    const start = screen.getByRole("button", { name: "Work on this PR" });
    expect((start as HTMLButtonElement).disabled).toBe(true);
  });

  it("names the required check when the forge only says the rules are not met", async () => {
    serve({ ...allowed, merge: no("rules") });
    const actions = mock.client.request.getMockImplementation();
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_list_checks") {
        const checks = mock.checksPayload(request.repo);
        const build = checks.checks[0];
        if (build) build.status = "in_progress";
        return { type: "forge_checks", checks };
      }
      return actions?.(request) ?? mock.defaultRequest(request);
    });
    await openPr();
    expect(await screen.findByText("A required check has not passed.")).toBeTruthy();
  });

  it("offers nothing for commits the page does not show, until it is read again", async () => {
    serve({ ...allowed, head_sha: "def456" });
    await openPr();
    expect(
      await screen.findByText(/New commits were pushed since you opened this page/),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Squash and merge" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    const before = requestsOfType("forge_get_pr");
    fireEvent.click(screen.getByRole("button", { name: "Show them" }));
    await waitFor(() => expect(requestsOfType("forge_get_pr")).toBe(before + 1));
  });

  it("sends a refused action's reason and asks again what is possible", async () => {
    serve(allowed, async () => {
      throw new ReinRequestError(
        protoError(
          "conflict",
          "new commits were pushed to this pull request since you looked at it",
        ),
      );
    });
    await openPr();
    const close = await screen.findByRole("button", { name: "Close" });
    const before = requestsOfType("forge_pr_actions");
    fireEvent.click(close);
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    expect(vi.mocked(pushToast).mock.calls[0]?.[0]).toMatchObject({
      title: "Nothing changed on #7.",
      description: "new commits were pushed to this pull request since you looked at it",
    });
    await waitFor(() => expect(requestsOfType("forge_pr_actions")).toBeGreaterThan(before));
  });

  it("does not claim that nothing changed when the answer was lost", async () => {
    serve(allowed, async () => {
      throw new Error("socket hung up");
    });
    await openPr();
    const close = await screen.findByRole("button", { name: "Close" });
    const before = requestsOfType("forge_get_pr");
    fireEvent.click(close);
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    expect(vi.mocked(pushToast).mock.calls[0]?.[0].title).toMatch(/^What happened to #7/);
    await waitFor(() => expect(requestsOfType("forge_get_pr")).toBe(before + 1));
  });

  it("asks twice before a close the forge cannot undo", async () => {
    serve({ ...allowed, reopen: no("unsupported") });
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "Close" }));
    expect(sent()).toHaveLength(0);
    expect(screen.getByText("GitHub cannot reopen a closed pull request.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close for good" }));
    expect(sent()).toHaveLength(0);
    await pauseBeforeConfirming();
    fireEvent.click(screen.getByRole("button", { name: "Close for good" }));
    await waitFor(() => expect(sent()[0]).toMatchObject({ action: { type: "close" } }));
  });

  it("requests changes with the comment box's text, and keeps it when it was not posted", async () => {
    serve(allowed, async () => ({
      type: "forge_pr_acted",
      pr: null,
      notice: "comment_not_posted",
    }));
    await openPr();
    const request = (await screen.findByRole("button", {
      name: "Request changes",
    })) as HTMLButtonElement;
    expect(request.disabled).toBe(true);
    const box = screen.getByLabelText("Comment on #7") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Add a test." } });
    fireEvent.click(request);
    await waitFor(() =>
      expect(sent()[0]).toMatchObject({
        action: { type: "review", verdict: "request_changes", body: "Add a test." },
      }),
    );
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    expect(box.value).toBe("Add a test.");
  });

  it("keeps the first line's indentation, which can make it code", async () => {
    serve(allowed);
    await openPr();
    const box = await screen.findByLabelText("Comment on #7");
    fireEvent.change(box, { target: { value: "\n    let a = 1;\n    a += 1;\n\nUse this.\n" } });
    fireEvent.click(await screen.findByRole("button", { name: "Request changes" }));
    await waitFor(() =>
      expect(sent()[0]).toMatchObject({
        action: { type: "review", body: "    let a = 1;\n    a += 1;\n\nUse this." },
      }),
    );
  });

  it("keeps words typed while a review was on its way", async () => {
    let answer: (body: ResponseBody) => void = () => undefined;
    serve(
      allowed,
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    await openPr();
    const box = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Nice." } });
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    await waitFor(() => expect(sent()).toHaveLength(1));
    expect(box.value, "sent words leave the box").toBe("");
    fireEvent.change(box, { target: { value: "One more thing" } });
    await act(async () => answer({ type: "forge_pr_acted", pr: null }));
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    const after = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    expect(after.value).toBe("One more thing");
  });

  it("brings a review's words back above what was typed since when it failed", async () => {
    let fail: (cause: Error) => void = () => undefined;
    serve(
      allowed,
      () =>
        new Promise((_, reject) => {
          fail = reject;
        }),
    );
    await openPr();
    const box = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Nice." } });
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    await waitFor(() => expect(sent()).toHaveLength(1));
    fireEvent.change(box, { target: { value: "One more thing" } });
    await act(async () => fail(new Error("no answer")));
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    const after = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    expect(after.value).toBe("Nice.\n\nOne more thing");
  });

  /** Holds every action until it is answered. */
  function held() {
    let settle: { resolve: (body: ResponseBody) => void; reject: (cause: Error) => void } | null =
      null;
    return {
      acted: () =>
        new Promise<ResponseBody>((resolve, reject) => {
          settle = { resolve, reject };
        }),
      answer: (body: ResponseBody) => act(async () => settle?.resolve(body)),
      lose: () => act(async () => settle?.reject(new Error("socket hung up"))),
    };
  }
  /** Changes what one request type answers from now on. */
  function answering(
    type: ClientRequest["type"],
    answer: (request: ClientRequest) => Promise<ResponseBody>,
  ) {
    const before = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) =>
      request.type === type ? answer(request) : before(request),
    );
  }
  /** The pull request as the forge has it, in another state or at another head. */
  async function read(patch: { state?: string; head_sha?: string }) {
    const body = await mock.defaultRequest({
      type: "forge_get_pr",
      account_id: null,
      repo,
      number: 7,
    });
    if (body.type !== "forge_pr") throw new Error(body.type);
    return { ...body.pr, summary: { ...body.pr.summary, ...patch } } as typeof body.pr;
  }
  const detail = async (patch: Parameters<typeof read>[0]): Promise<ResponseBody> => ({
    type: "forge_pr",
    pr: await read(patch),
  });
  const reconnect = () =>
    act(async () => {
      for (const listener of [...mock.state.readyListeners]) listener({ reconnected: true });
    });
  const badge = (name: string) =>
    document.querySelector(".q-pr-meta .q-badge")?.textContent === name;
  const confirmMerge = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    await pauseBeforeConfirming();
    fireEvent.click(screen.getByRole("button", { name: "Confirm merge" }));
    await waitFor(() => expect(sent()).toHaveLength(1));
  };

  it("gives a merge the time a forge needs, not the ordinary request's", async () => {
    serve(allowed);
    await openPr();
    await confirmMerge();
    const call = mock.client.request.mock.calls.find(
      ([request]) => request.type === "forge_act_on_pr",
    ) as unknown[];
    expect(call[1]).toEqual({ timeoutMs: PR_ACTION_TIMEOUT_MS });
  });

  it("keeps the page through a lost answer offline, claims no state, and heals by itself", async () => {
    const merge = held();
    serve(allowed, merge.acted);
    await openPr();
    const box = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Half a thought" } });
    await confirmMerge();
    answering("forge_get_pr", async () => {
      throw new Error("not connected");
    });
    await merge.lose();
    expect(await screen.findByText(/#7 could not be read again/)).toBeTruthy();
    // It may be merged by now: neither Open nor another Merge.
    expect(badge("State unknown")).toBe(true);
    expect(screen.queryByRole("button", { name: "Squash and merge" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(screen.queryByText("No conflicts")).toBeNull();
    // What is on the page, and the box being typed in, is not replaced.
    expect(screen.getByText("Fixes the widget.")).toBeTruthy();
    expect(screen.getByLabelText("Comment on #7")).toBe(box);
    expect(box.value).toBe("Half a thought");

    answering("forge_get_pr", () => detail({ state: "merged" }));
    await reconnect();
    await waitFor(() => expect(badge("Merged")).toBe(true));
    expect(screen.queryByText(/could not be read again/)).toBeNull();
    expect(screen.getByLabelText("Comment on #7")).toBe(box);
  });

  it("opens by itself after a first read that failed offline", async () => {
    answering("forge_get_pr", async () => {
      throw new Error("not connected");
    });
    render(<PullRequestsPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await screen.findByText("This pull request did not load");
    answering("forge_get_pr", () => detail({}));
    await reconnect();
    expect(await screen.findByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
  });

  it("reads the state itself when the answer came without it", async () => {
    serve(allowed);
    await openPr();
    await screen.findByRole("button", { name: "Squash and merge" });
    let answer: () => void = () => undefined;
    answering(
      "forge_get_pr",
      () =>
        new Promise((resolve) => {
          answer = () => void detail({ state: "merged" }).then(resolve);
        }),
    );
    await confirmMerge();
    await waitFor(() => expect(badge("State unknown")).toBe(true));
    expect(screen.queryByText("Loading pull requests")).toBeNull();
    await act(async () => answer());
    await waitFor(() => expect(badge("Merged")).toBe(true));
  });

  it("does not let a read that began before the merge bring Open back", async () => {
    const merge = held();
    serve(allowed, merge.acted);
    await openPr();
    await confirmMerge();
    // A failed read is tried again on a reconnect; this one answers late.
    let late: () => void = () => undefined;
    answering("forge_get_pr", async () => {
      throw new Error("not connected");
    });
    await merge.lose();
    await screen.findByText(/could not be read again/);
    answering(
      "forge_get_pr",
      () =>
        new Promise((resolve) => {
          late = () => void detail({ state: "open" }).then(resolve);
        }),
    );
    await reconnect();
    // Meanwhile a second window's page of the same pull request closed it.
    const place = JSON.stringify([null, "acct_1", "pull", repo.base_url, "acme/widget", "7"]);
    const closed = await read({ state: "closed" });
    act(() => {
      beginPrWrite(place, "act", "close");
      endPrWrite(place, "act", {
        pr: closed,
        from: {
          client: mock.client as unknown as ReinClient,
          account: "acct_1",
          subject: prKey(repo, 7),
          era: 0,
        },
      });
    });
    expect(badge("Closed")).toBe(true);
    await act(async () => late());
    expect(badge("Closed")).toBe(true);
  });

  it("shows a newer head only when the person asks for it", async () => {
    serve(allowed);
    await openPr();
    await screen.findByRole("button", { name: "Squash and merge" });
    answering("forge_get_pr", () => detail({ head_sha: "def456" }));
    answering("forge_pr_actions", async () => ({
      type: "forge_pr_actions",
      actions: { ...allowed, head_sha: "def456" },
    }));
    // The answer has no pull request, so it is read again, at a commit nobody looked at.
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(await screen.findByText(/New commits were pushed/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show them" }));
    // The button is there and waits until the new commits are on screen.
    const approve = () => screen.getByRole<HTMLButtonElement>("button", { name: "Approve" });
    await waitFor(() => expect(approve().disabled).toBe(false));
    fireEvent.click(approve());
    await waitFor(() => expect(sent().at(-1)).toMatchObject({ head_sha: "def456" }));
  });

  it("leaves the box and its focus alone when a review with a comment lands", async () => {
    const review = held();
    serve(allowed, review.acted);
    await openPr();
    const box = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Nice." } });
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    await waitFor(() => expect(sent()).toHaveLength(1));
    box.focus();
    fireEvent.change(box, { target: { value: "One mo" } });
    let list: () => void = () => undefined;
    answering(
      "forge_list_pr_comments",
      (request) =>
        new Promise((resolve) => {
          list = () => void mock.defaultRequest(request).then(resolve);
        }),
    );
    await review.answer({ type: "forge_pr_acted", pr: await read({}) });
    // The list is being read again: typing goes on in the same box.
    expect(document.activeElement).toBe(box);
    fireEvent.change(box, { target: { value: "One more" } });
    await act(async () => list());
    expect(document.activeElement).toBe(box);
    expect(box.value).toBe("One more");
  });

  it("knows an action is still running after the page was left, and shows how it ended", async () => {
    const approval = held();
    serve(allowed, approval.acted);
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    await waitFor(() => expect(sent()).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Pull requests" }));
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    const running = (await screen.findByRole("button", {
      name: "Approving…",
    })) as HTMLButtonElement;
    expect(running.disabled).toBe(true);
    const merge = screen.getByRole("button", { name: "Squash and merge" }) as HTMLButtonElement;
    expect(merge.disabled).toBe(true);
    fireEvent.click(running);
    expect(sent()).toHaveLength(1);
    await approval.answer({ type: "forge_pr_acted", pr: await read({ state: "closed" }) });
    // The page opened since is the one that shows it.
    expect(badge("Closed")).toBe(true);
    expect(screen.queryByRole("button", { name: "Approving…" })).toBeNull();
  });

  it("does not hand the pull request over twice, or post twice, across a visit elsewhere", async () => {
    mock.client.prActions = false;
    for (const type of ["forge_comment"] as const) {
      answering(type, () => new Promise(() => undefined));
    }
    await openPr();
    const box = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Once" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(requestsOfType("forge_comment")).toBe(1));
    fireEvent.click(screen.getByRole("button", { name: "Pull requests" }));
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    const again = (await screen.findByLabelText("Comment on #7")) as HTMLTextAreaElement;
    fireEvent.change(again, { target: { value: "Twice" } });
    const post = screen.getByRole("button", { name: "Posting…" }) as HTMLButtonElement;
    expect(post.disabled).toBe(true);
    fireEvent.keyDown(again, { key: "Enter", ctrlKey: true });
    expect(requestsOfType("forge_comment")).toBe(1);
    expect(again.value).toBe("Twice");
  });

  it("gives the reasons of Request changes and Resolve as text the button names", async () => {
    serve({ ...allowed, resolve_threads: no("unsupported") });
    answering("forge_list_pr_comments", async () => ({
      type: "forge_comments",
      page: {
        repo,
        number: 7,
        comments: [],
        threads: [
          {
            thread_id: "PRRT_1",
            path: "src/lib.rs",
            line: 12,
            side: "right",
            resolved: false,
            outdated: false,
            comments: [],
          },
        ],
        reviews: [],
        has_more: false,
      },
    }));
    await openPr();
    const reason = async (name: string) => {
      const button = await screen.findByRole("button", { name });
      expect((button as HTMLButtonElement).disabled).toBe(true);
      expect(button.closest("[title]")).toBeNull();
      return document.getElementById(button.getAttribute("aria-describedby") ?? "")?.textContent;
    };
    expect(await reason("Request changes")).toBe(
      "To request changes, write what should change first.",
    );
    expect(await reason("Resolve")).toBe(
      "Conversations cannot be resolved here. GitHub does not offer this through its API.",
    );
    fireEvent.change(screen.getByLabelText("Comment on #7"), { target: { value: "Add a test." } });
    expect(screen.queryByText(/To request changes/)).toBeNull();
  });

  it("leaves no empty section on a merged pull request", async () => {
    serve({ ...allowed, merge: no("not_applicable") });
    answering("forge_get_pr", async () => ({
      type: "forge_pr",
      pr: { ...(await read({ state: "merged" })), mergeable: "unknown" },
    }));
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_pr_actions")).toBeGreaterThan(0));
    for (const section of document.querySelectorAll(".q-side-sec")) {
      expect(section.childElementCount).toBeGreaterThan(0);
    }
  });

  it("starts work in this repository's folder at the commit on screen", async () => {
    serve(allowed);
    const repoRemote = { remote: "origin", repo, url: "https://github.com/acme/widget.git" };
    const served = mock.client.request.getMockImplementation();
    mock.client.request.mockImplementation(async (request: ClientRequest) =>
      request.type === "forge_detect_repo"
        ? { type: "forge_repos", repos: [repoRemote] }
        : (served?.(request) ?? mock.defaultRequest(request)),
    );
    mock.state.threads = {
      thr_1: {
        thread_id: "thr_1",
        title: "Other work",
        host: "host_a",
        harness: "codex",
        model: "m",
        workspace_path: "/code/widget",
        branch: "other",
        last_activity: "2026-01-02T00:00:00Z",
      },
    };
    await openPr();
    const start = (await screen.findByRole("button", {
      name: "Work on this PR",
    })) as HTMLButtonElement;
    await waitFor(() => expect(start.disabled).toBe(false));
    fireEvent.click(start);
    expect(openNewThread).toHaveBeenCalledWith({
      host: "host_a",
      workspace: "/code/widget",
      aside: true,
      carry: {
        text: "Look at this pull request and tell me what it still needs.",
        pull: { repo, number: 7, headSha: "abc123", title: "Fix the widget", accountId: "acct_1" },
      },
    });
  });
});

describe("the pull requests page in another language", () => {
  afterEach(async () => {
    vi.useRealTimers();
    await setLocalePreference("en");
  });

  it("writes the detail's age out in Japanese, not as a narrow column unit", async () => {
    // Only the clock is faked, so the page's own timers still run.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-01-01T03:00:00Z"));
    await setLocalePreference("ja");
    render(<PullRequestsPage />);

    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    expect(await screen.findByText(/alice が作成（3 時間前）/)).toBeTruthy();
    expect(screen.queryByText(/3h前/)).toBeNull();
  });

  it("words the list, its chips and the detail in Spanish, and keeps forge text as sent", async () => {
    await setLocalePreference("es");
    render(<PullRequestsPage />);

    expect(await screen.findByText("Abierto")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Pull requests" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Abiertos" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Por revisar" })).toBeTruthy();
    expect(screen.getByText("Todas las comprobaciones superadas")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Actualizar pull requests" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Fix the widget/ }));
    expect(await screen.findByText(/1 commit ·/)).toBeTruthy();
    expect(screen.getByRole("tab", { name: /Conversación/ })).toBeTruthy();
    expect(screen.getByText(/abierto por alice hace \d+ (días|meses|semanas)/)).toBeTruthy();
    expect(screen.getByText("1 de 1 superadas")).toBeTruthy();
    expect(screen.getByText("Sin conflictos")).toBeTruthy();
    expect(screen.getAllByText(/· obligatoria/).length).toBeGreaterThan(0);

    fireEvent.click(screen.getByRole("tab", { name: /Archivos/ }));
    expect(await screen.findByText("No se cargó el diff")).toBeTruthy();
    // The forge's own error is shown as it was sent.
    expect(screen.getByText(/the diff failed/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reintentar" })).toBeTruthy();
  });
});

describe("what stays on screen", () => {
  /** Answers one request type with `answer`, and the rest as before. */
  function answering(
    type: ClientRequest["type"],
    answer: (request: ClientRequest) => Promise<ResponseBody>,
  ) {
    const before = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) =>
      request.type === type ? answer(request) : before(request),
    );
  }
  /** Holds one request type until it is let go. */
  function hold(type: ClientRequest["type"]) {
    const waiting: Array<() => void> = [];
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    answering(type, async (request) => {
      await new Promise<void>((resolve) => waiting.push(resolve));
      return served(request);
    });
    return () =>
      act(async () => {
        for (const go of waiting.splice(0)) go();
      });
  }
  const rowActions = () =>
    answering("forge_list_accounts", async (request) => {
      const body = await mock.defaultRequest(request);
      return body.type === "forge_accounts" ? { ...body, capabilities: [withActions] } : body;
    });
  const row = () => screen.getByRole("button", { name: /Fix the widget/ });
  const back = () => fireEvent.click(screen.getByRole("button", { name: "Pull requests" }));
  const tab = (name: RegExp) => screen.getByRole("tab", { name });
  const store = (state: Partial<typeof mock.state>) =>
    act(async () => {
      Object.assign(mock.state, state);
      for (const listener of [...mock.storeListeners]) listener();
    });

  afterEach(() => {
    mock.state.connection = { status: "ready" };
  });

  it("draws the last rows on a second visit, with no action until they are read again", async () => {
    rowActions();
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: "Close #7" });
    cleanup();

    const accounts = hold("forge_list_accounts");
    const list = hold("forge_list_prs");
    render(<PullRequestsPage />);
    expect(row()).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Close #7" })).toBeNull();
    await accounts();
    expect(screen.queryByRole("button", { name: "Close #7" })).toBeNull();
    await list();
    expect(await screen.findByRole("button", { name: "Close #7" })).toBeTruthy();
  });

  it("forgets what an account read once that account may do something else", async () => {
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    cleanup();

    rowActions();
    hold("forge_list_prs");
    render(<PullRequestsPage />);
    expect(row()).toBeTruthy();
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: /Fix the widget/ })).toBeNull(),
    );
  });

  it("shows no old rows for a repository that may not be read any more", async () => {
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    cleanup();
    answering("forge_list_prs", async () => {
      throw new ReinRequestError(protoError("forbidden", "no access"));
    });
    render(<PullRequestsPage />);
    expect(await screen.findByText("no access")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Fix the widget/ })).toBeNull();
  });

  it("opens with the row's title and state in the final frame, and claims nothing else", async () => {
    mock.client.prActions = true;
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    hold("forge_get_pr");
    hold("forge_list_checks");
    hold("forge_list_pr_comments");
    hold("forge_list_pr_commits");
    fireEvent.click(row());

    expect(screen.getByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
    expect(document.querySelector(".q-pr-meta .q-badge")?.textContent).toBe("Open");
    expect(document.querySelector(".q-pr-meta")?.textContent).toContain("alice/fix");
    expect(document.querySelector(".q-cmt-h b")?.textContent).toBe("alice");
    // Not known yet is not zero.
    for (const name of [/^Conversation/, /^Checks/, /^Commits/, /^Files/]) {
      expect(tab(name).querySelector("[data-slot=tabs-count]")?.textContent).not.toBe("0");
    }
    expect(screen.queryByText("No reviews yet.")).toBeNull();
    for (const name of ["Comment", "Approve", "Squash and merge"]) {
      expect(screen.queryByRole("button", { name })).toBeNull();
    }
    const hand = screen.getByRole<HTMLButtonElement>("button", { name: "Hand PR to agent" });
    expect(hand.disabled).toBe(true);
  });

  it("keeps the checks on screen while a reconnect reads them again", async () => {
    await openPr();
    fireEvent.click(tab(/Checks/));
    await screen.findAllByText("build");
    hold("forge_list_checks");
    act(() => {
      for (const listener of [...mock.state.readyListeners]) listener({ reconnected: true });
    });
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(2));
    expect(screen.getAllByText("build").length).toBeGreaterThan(0);
    expect(screen.queryByText("Loading checks…")).toBeNull();
  });

  it("reads nothing again when the same session resumes", async () => {
    withThreads([thread("Widget fix", { branch: "alice/fix" })]);
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    await waitFor(() => expect(requestsOfType("forge_repo_info")).toBe(1));
    await act(async () => undefined);
    const before = mock.client.request.mock.calls.length;
    await store({ connection: { status: "degraded" } });
    await store({ connection: { status: "ready" } });
    expect(mock.client.request.mock.calls).toHaveLength(before);
  });

  it("comes back to every loaded page, and reads as many again in place", async () => {
    answering("forge_list_prs", async (request) => {
      const body = await mock.defaultRequest(request);
      if (request.type !== "forge_list_prs" || body.type !== "forge_prs") return body;
      const page = request.page ?? 1;
      return {
        ...body,
        page,
        has_more: page === 1,
        prs: body.prs.map((pr) => ({ ...pr, number: page * 7 + 14, title: `PR on page ${page}` })),
      };
    });
    render(<PullRequestsPage />);
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    fireEvent.click(await screen.findByRole("button", { name: /PR on page 2/ }));
    mock.client.request.mockClear();
    back();
    expect(screen.getByRole("button", { name: /PR on page 1/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /PR on page 2/ })).toBeTruthy();
    await waitFor(() => expect(sent("forge_list_prs").map(({ page }) => page)).toEqual([1, 2]));
    // Only the list: neither the accounts nor any workspace's remotes.
    expect(requestsOfType("forge_list_accounts")).toBe(0);
    expect(screen.getAllByRole("button", { name: /PR on page 2/ })).toHaveLength(1);
  });

  it("puts the focus back on the row that was opened", async () => {
    render(<PullRequestsPage />);
    const pressed = await screen.findByRole("button", { name: /Fix the widget/ });
    pressed.focus();
    fireEvent.click(pressed);
    // A browser takes the focus from what it hides; jsdom does not.
    act(() => pressed.blur());
    act(() => screen.getByRole("button", { name: "Pull requests" }).focus());
    back();
    expect(document.activeElement).toBe(pressed);
  });

  it.each([
    ["keeps the pull request and its tab when only the layout changes", "pulls", true],
    ["starts at the list after a visit elsewhere", "usage", false],
  ])("%s", async (_what, surface, kept) => {
    await openPr();
    fireEvent.click(tab(/Commits/));
    mock.state.ui.route = { kind: "placeholder", surface };
    cleanup();
    render(<PullRequestsPage />);
    if (kept) {
      expect(tab(/Commits/).getAttribute("aria-selected")).toBe("true");
    } else {
      expect(screen.queryByRole("tab")).toBeNull();
      expect(row()).toBeTruthy();
    }
  });

  it("lists the open thread's repository while another workspace still answers", async () => {
    window.history.replaceState({}, "", "/");
    const workspaces = Array.from({ length: 9 }, (_, index) =>
      thread(`Slow ${index}`, { workspace_path: `/code/slow-${index}` }),
    );
    withThreads([...workspaces, thread("Open", { workspace_path: "/code/widget" })], (request) =>
      request.type === "forge_detect_repo" && request.workspace !== "/code/widget"
        ? new Promise<ResponseBody>(() => undefined)
        : null,
    );
    mock.state.ui.selectedThreadId = "Open";
    render(<PullRequestsPage />);
    expect(await screen.findByRole("button", { name: /Fix the widget/ })).toBeTruthy();
    // The open thread's own answered, and four others are being asked.
    expect(requestsOfType("forge_detect_repo")).toBe(5);
  });

  it("starts the read with the press, and never for a pointer that only rests", async () => {
    render(<PullRequestsPage />);
    await screen.findByRole("button", { name: /Fix the widget/ });
    // Reading one makes the computer watch it, so looking at a list must not.
    fireEvent.pointerEnter(row(), { pointerType: "mouse" });
    fireEvent.pointerMove(row(), { pointerType: "mouse" });
    await act(async () => new Promise((resolve) => setTimeout(resolve, 200)));
    expect(requestsOfType("forge_get_pr")).toBe(0);
    mock.state.slow = true;
    fireEvent.pointerDown(row(), { pointerType: "mouse", button: 0 });
    expect(requestsOfType("forge_get_pr")).toBe(0);
    mock.state.slow = false;
    fireEvent.pointerDown(row(), { pointerType: "mouse", button: 0 });
    expect(requestsOfType("forge_get_pr")).toBe(1);
    fireEvent.click(row());
    await screen.findByText(/1 commit ·/);
    expect(requestsOfType("forge_get_pr")).toBe(1);
  });

  it("reads no patch again when an unrelated thread changes, and none of a folded file", async () => {
    const files = ["a.ts", "b.ts"].map((path) => ({
      path,
      previous_path: null,
      status: "modified" as const,
      additions: 1,
      deletions: 0,
      patch: `@@ -1 +1,2 @@\n keep\n+added to ${path}`,
      binary: false,
      truncated: false,
    }));
    withThreads([thread("Elsewhere", { workspace_path: "/code/gadget" })], (request) =>
      request.type === "forge_get_pr_diff"
        ? {
            type: "forge_diff",
            diff: { repo, number: 7, files, page: 1, per_page: 30, has_more: false },
          }
        : null,
    );
    await openPr();
    expect(parsePatch).not.toHaveBeenCalled();
    fireEvent.click(tab(/Files/));
    await screen.findByText("added to a.ts");
    vi.mocked(parsePatch).mockClear();
    await store({
      threads: {
        Elsewhere: thread("Elsewhere", {
          workspace_path: "/code/gadget",
          agent_state: "running_tool",
          last_activity: "2026-01-05T00:00:00Z",
        }),
      },
    });
    expect(parsePatch).not.toHaveBeenCalled();
    // Marking one file folds it, and reads neither.
    fireEvent.click(screen.getByRole("checkbox", { name: "Viewed: a.ts" }));
    expect(screen.queryByText("added to a.ts")).toBeNull();
    expect(parsePatch).not.toHaveBeenCalled();
  });
});

describe("acting only on what was read", () => {
  const yes = { available: true, block: null };
  const none = { available: false, block: "not_applicable" as const };
  const offer = (head_sha = "abc123"): ResponseBody => ({
    type: "forge_pr_actions",
    actions: {
      repo,
      number: 7,
      head_sha,
      head_repo: null,
      merge_methods: ["squash"],
      merge: yes,
      approve: yes,
      request_changes: yes,
      close: yes,
      reopen: none,
      mark_ready: none,
      resolve_threads: yes,
      start: yes,
    },
  });
  const diffOf = (text: string): ResponseBody => ({
    type: "forge_diff",
    diff: {
      repo,
      number: 7,
      files: [
        {
          path: "a.ts",
          previous_path: null,
          status: "modified",
          additions: 1,
          deletions: 0,
          patch: `@@ -1 +1,2 @@\n keep\n+${text}`,
          binary: false,
          truncated: false,
        },
      ],
      page: 1,
      per_page: 30,
      has_more: false,
    },
  });
  const conversation: ForgeReviewThread = {
    thread_id: "PRRT_1",
    path: "a.ts",
    line: 2,
    side: "right",
    resolved: false,
    outdated: false,
    comments: [],
  };
  /** The forge as it is now; a test changes it, or holds one answer back. */
  let forge: {
    head: string;
    base: string;
    baseSha: string | null;
    checksHead: string;
    threads: ForgeReviewThread[];
    diff: () => Promise<ResponseBody>;
    fail: ClientRequest["type"] | null;
    atHead: boolean;
    held: Partial<Record<ClientRequest["type"], Promise<void>>>;
  };
  const hold = (type: ClientRequest["type"]) => {
    let go: () => void = () => {};
    forge.held[type] = new Promise<void>((resolve) => {
      go = resolve;
    });
    return () =>
      act(async () => {
        delete forge.held[type];
        go();
      });
  };

  beforeEach(() => {
    forge = {
      head: "abc123",
      base: "main",
      baseSha: "def456",
      checksHead: "abc123",
      threads: [conversation],
      diff: async () => diffOf("first"),
      fail: null,
      atHead: true,
      held: {},
    };
    mock.client.prActions = true;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      await forge.held[request.type];
      if (forge.fail === request.type) throw new Error(`${request.type} failed`);
      // Not after the shared answers: those refuse every diff.
      if (request.type === "forge_get_pr_diff") return forge.diff();
      const body = await mock.defaultRequest(request);
      switch (request.type) {
        case "forge_pr_actions":
          return offer(forge.head);
        case "forge_list_checks": {
          const checks = mock.checksPayload(request.repo);
          return {
            type: "forge_checks",
            checks: {
              ...checks,
              head_sha: forge.checksHead,
              state: "failing",
              failed: 1,
              rerun: {
                supported: true,
                reason: null,
                ...(forge.atHead ? { at_head: true } : {}),
              },
            },
          };
        }
        default:
          if (body.type === "forge_pr") {
            Object.assign(body.pr.summary, { head_sha: forge.head, base_branch: forge.base });
            body.pr.base_sha = forge.baseSha;
          }
          if (body.type === "forge_comments") body.page.threads = forge.threads;
          return body;
      }
    });
  });

  const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });
  const usable = (name: string) => waitFor(() => expect(button(name).disabled).toBe(false));
  const settle = () => act(async () => undefined);
  const tab = (name: RegExp) => fireEvent.click(screen.getByRole("tab", { name }));
  const reconnect = () =>
    act(async () => {
      for (const listener of [...mock.state.readyListeners]) listener({ reconnected: true });
    });

  it("approves a commit only over its own diff, however the header came to name it", async () => {
    forge.fail = "forge_get_pr";
    render(<PullRequestsPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await screen.findByText("This pull request did not load");
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(1));
    await settle();

    // Somebody pushes, and the header is read by itself.
    forge.fail = null;
    forge.head = "def456";
    forge.checksHead = "def456";
    const go = hold("forge_get_pr_diff");
    forge.diff = async () => diffOf("second");
    await reconnect();
    await screen.findByText(/1 commit ·/);
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(2));
    await screen.findByRole("button", { name: "Approve" });
    await settle();
    expect(button("Approve").disabled).toBe(true);
    expect(button("Squash and merge").disabled).toBe(true);

    await go();
    await usable("Approve");
    fireEvent.click(button("Approve"));
    await waitFor(() => expect(sent("forge_act_on_pr")).toMatchObject([{ head_sha: "def456" }]));
  });

  /** Reads the pull request alone again, as an edit of its title does. */
  const readHeader = async () => {
    const before = requestsOfType("forge_get_pr");
    act(() => endPrWrite(prPlace(null, "acct_1", repo, 7), "act", { read: ["pr"] }));
    await waitFor(() => expect(requestsOfType("forge_get_pr")).toBe(before + 1));
    await settle();
  };

  it("approves no files of an earlier base commit, though head and branch are the same", async () => {
    await openPr();
    await usable("Approve");
    // Asked for from the row, beside the pull request, which then named its base: once is enough.
    expect(requestsOfType("forge_get_pr_diff")).toBe(1);

    // Something else was merged into main.
    forge.baseSha = "fed789";
    const go = hold("forge_get_pr_diff");
    forge.diff = async () => diffOf("second");
    await readHeader();
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(2));
    expect(button("Approve").disabled).toBe(true);
    expect(button("Squash and merge").disabled).toBe(true);
    await go();
    await usable("Approve");
    tab(/Files/);
    expect(await screen.findByText("second")).toBeTruthy();

    // Read again without another base, the files are not.
    tab(/Conversation/);
    await readHeader();
    expect(requestsOfType("forge_get_pr_diff")).toBe(2);
    expect(button("Approve").disabled).toBe(false);
  });

  it("takes the base of the pull request that was read beside the files, and of no later one", async () => {
    // The files were there long before anything named the base they are of.
    forge.fail = "forge_get_pr";
    render(<PullRequestsPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await screen.findByText("This pull request did not load");
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(1));
    await settle();

    forge.fail = null;
    forge.baseSha = "fed789";
    const go = hold("forge_get_pr_diff");
    await reconnect();
    await screen.findByText(/1 commit ·/);
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(2));
    await screen.findByRole("button", { name: "Approve" });
    await settle();
    expect(button("Approve").disabled).toBe(true);
    await go();
    await usable("Approve");
  });

  it.each([
    ["comments", "forge_list_pr_comments"],
    ["checks", "forge_list_checks"],
    ["commits", "forge_list_pr_commits"],
    ["diff", "forge_get_pr_diff"],
  ] as const)(
    "takes refused %s out of what the next visit starts with, before the pull request is read",
    async (part, type) => {
      await openPr();
      await usable("Approve");
      const memory = prMemory(mock.client as unknown as ReinClient);
      const place = prPlace(null, "acct_1", repo, 7);
      await waitFor(() => expect(memory.detail(place)?.[part]).toBeTruthy());
      cleanup();

      // The pull request itself never answers on this visit.
      hold("forge_get_pr");
      const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
      mock.client.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === type) {
          throw new ReinRequestError(protoError("forbidden", "no access"));
        }
        return served(request);
      });
      await openPr();
      await waitFor(() => expect(memory.detail(place)?.[part]).toBeNull());
      expect(memory.detail(place)?.pr).toBeTruthy();
    },
  );

  /** From now on `type` is refused, but only once that is let go. */
  const refuseLater = (type: ClientRequest["type"]) => {
    let refuse: () => void = () => {};
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== type) return served(request);
      await refused;
      throw new ReinRequestError(protoError("forbidden", "no access"));
    });
    return () => act(async () => refuse());
  };

  it.each([
    ["comments", "forge_list_pr_comments"],
    ["checks", "forge_list_checks"],
    ["commits", "forge_list_pr_commits"],
    ["diff", "forge_get_pr_diff"],
  ] as const)("forgets %s that are refused after the page was left", async (part, type) => {
    await openPr();
    await usable("Approve");
    const memory = prMemory(mock.client as unknown as ReinClient);
    const place = prPlace(null, "acct_1", repo, 7);
    await waitFor(() => expect(memory.detail(place)?.[part]).toBeTruthy());
    cleanup();

    hold("forge_get_pr");
    const refuse = refuseLater(type);
    const before = requestsOfType(type);
    await openPr();
    await waitFor(() => expect(requestsOfType(type)).toBe(before + 1));
    cleanup();
    expect(memory.detail(place)?.[part]).toBeTruthy();
    await refuse();
    expect(memory.detail(place)?.[part]).toBeNull();
    expect(memory.detail(place)?.pr).toBeTruthy();
  });

  it.each(["forge_get_pr", "forge_list_prs"] as const)(
    "forgets the repository when %s is refused after the page was left",
    async (type) => {
      await openPr();
      await usable("Approve");
      const memory = prMemory(mock.client as unknown as ReinClient);
      const place = prPlace(null, "acct_1", repo, 7);
      await waitFor(() => expect(memory.detail(place)).not.toBeNull());
      cleanup();

      const refuse = refuseLater(type);
      const before = requestsOfType(type);
      render(<PullRequestsPage />);
      if (type === "forge_get_pr") {
        fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
      }
      await waitFor(() => expect(requestsOfType(type)).toBe(before + 1));
      cleanup();
      expect(memory.detail(place)).not.toBeNull();
      await refuse();
      expect(memory.detail(place)).toBeNull();
    },
  );

  it("forgets the repository when a read that a press began is refused, though nothing opened", async () => {
    await openPr();
    await usable("Approve");
    const memory = prMemory(mock.client as unknown as ReinClient);
    const place = prPlace(null, "acct_1", repo, 7);
    await waitFor(() => expect(memory.detail(place)).not.toBeNull());
    cleanup();

    const lists = requestsOfType("forge_list_prs");
    const refuse = refuseLater("forge_get_pr");
    const before = requestsOfType("forge_get_pr");
    render(<PullRequestsPage />);
    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    await waitFor(() => expect(requestsOfType("forge_list_prs")).toBe(lists + 1));
    await settle();
    // Let go beside the row: there is no click.
    fireEvent.pointerDown(row, { pointerType: "mouse", button: 0 });
    await waitFor(() => expect(requestsOfType("forge_get_pr")).toBe(before + 1));
    expect(memory.detail(place)).not.toBeNull();
    await refuse();
    expect(memory.detail(place)).toBeNull();
  });

  it("takes comments off the next visit too, when the one before is refused them late", async () => {
    await openPr();
    await screen.findByRole("button", { name: "Reply" });
    await usable("Approve");
    cleanup();

    // Until the pull request itself is read, both visits show what the first one kept.
    hold("forge_get_pr");
    const answering = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    const refuse = refuseLater("forge_list_pr_comments");
    const before = requestsOfType("forge_list_pr_comments");
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_list_pr_comments")).toBe(before + 1));
    cleanup();

    // Its own read is on its way, and what the first visit left is there meanwhile.
    mock.client.request.mockImplementation(answering);
    const go = hold("forge_list_pr_comments");
    await openPr();
    await screen.findByRole("button", { name: "Reply" });
    await waitFor(() => expect(requestsOfType("forge_list_pr_comments")).toBe(before + 2));
    await refuse();
    expect(screen.queryByRole("button", { name: "Reply" })).toBeNull();
    // What it asked for before that counts no more: it asks again, and that answer stands.
    await waitFor(() => expect(requestsOfType("forge_list_pr_comments")).toBe(before + 3));
    await go();
    expect(await screen.findByRole("button", { name: "Reply" })).toBeTruthy();
  });

  it.each(["forge_list_prs", "forge_list_accounts"] as const)(
    "does not load for ever when %s is refused to the visit before",
    async (type) => {
      const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
      const refuse = refuseLater(type);
      const first = render(<PullRequestsPage />);
      await waitFor(() => expect(requestsOfType(type)).toBe(1));
      first.unmount();

      // This visit's own list is on its way when the refusal of the first one comes.
      mock.client.request.mockImplementation(served);
      const go = hold("forge_list_prs");
      render(<PullRequestsPage />);
      const lists = type === "forge_list_prs" ? 2 : 1;
      await waitFor(() => expect(requestsOfType("forge_list_prs")).toBe(lists));
      await refuse();
      await waitFor(() => expect(requestsOfType("forge_list_prs")).toBeGreaterThan(lists));
      await go();
      expect(await screen.findByRole("button", { name: /Fix the widget/ })).toBeTruthy();
    },
  );

  it("does not load for ever when Load more is refused to the visit before", async () => {
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    let refuse: () => void = () => {};
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      const body = await served(request);
      if (request.type !== "forge_list_prs" || body.type !== "forge_prs") return body;
      if (request.page === 1) return { ...body, has_more: true };
      await refused;
      throw new ReinRequestError(protoError("forbidden", "no access"));
    });
    const first = render(<PullRequestsPage />);
    await usable("Load more");
    fireEvent.click(button("Load more"));
    await waitFor(() => expect(sent("forge_list_prs").some(({ page }) => page === 2)).toBe(true));
    first.unmount();

    const go = hold("forge_list_prs");
    const before = requestsOfType("forge_list_prs");
    render(<PullRequestsPage />);
    await waitFor(() => expect(requestsOfType("forge_list_prs")).toBe(before + 1));
    await act(async () => refuse());
    await waitFor(() => expect(requestsOfType("forge_list_prs")).toBeGreaterThan(before + 1));
    await go();
    expect(await screen.findByRole("button", { name: /Fix the widget/ })).toBeTruthy();
    await usable("Load more");
  });

  it("reads the list again when a pull request that was closed is refused", async () => {
    const refuse = refuseLater("forge_get_pr");
    render(<PullRequestsPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await waitFor(() => expect(requestsOfType("forge_get_pr")).toBe(1));
    fireEvent.click(button("Pull requests"));
    await waitFor(() => expect(requestsOfType("forge_list_prs")).toBe(2));
    await settle();
    await refuse();
    // It says for itself whether it may stay, and does not wait for ever.
    await waitFor(() => expect(requestsOfType("forge_list_prs")).toBe(3));
    expect(await screen.findByRole("button", { name: /Fix the widget/ })).toBeTruthy();
  });

  it("does not say that checks did not run again when the answer was lost", async () => {
    await openPr();
    await usable("Re-run failed");
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_rerun_checks") {
        throw new ReinRequestError(clientProto("internal", "requestTimeout"));
      }
      return served(request);
    });
    vi.mocked(pushToast).mockClear();
    const before = requestsOfType("forge_list_checks");
    fireEvent.click(button("Re-run failed"));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Whether the checks run again is not known." }),
      ),
    );
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBeGreaterThan(before));
  });

  it("has the comment box where it stays, before the pull request is read again", async () => {
    await openPr();
    await screen.findByLabelText("Comment on #7");
    cleanup();
    const go = hold("forge_get_pr");
    await openPr();
    const box = await screen.findByLabelText<HTMLTextAreaElement>("Comment on #7");
    fireEvent.change(box, { target: { value: "Early words" } });
    await settle();
    // Nothing goes out to a state nobody has read on this visit.
    expect(button("Comment").disabled).toBe(true);
    await go();
    await usable("Comment");
    expect(screen.getByLabelText("Comment on #7")).toBe(box);
    expect(box.value).toBe("Early words");
  });

  it("does not call a comment refused when its answer was lost", async () => {
    await openPr();
    const box = await screen.findByLabelText<HTMLTextAreaElement>("Comment on #7");
    fireEvent.change(box, { target: { value: "Whose answer is lost" } });
    await usable("Comment");
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_comment") {
        throw new ReinRequestError(clientProto("internal", "requestTimeout"));
      }
      return served(request);
    });
    vi.mocked(pushToast).mockClear();
    const before = requestsOfType("forge_list_pr_comments");
    fireEvent.click(button("Comment"));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Whether the comment was posted is not known." }),
      ),
    );
    await waitFor(() => expect(requestsOfType("forge_list_pr_comments")).toBeGreaterThan(before));
  });

  it("takes the files away, here and in memory, when more of them are refused", async () => {
    const page = await forge.diff();
    if (page.type !== "forge_diff") throw new Error(page.type);
    page.diff.has_more = true;
    forge.diff = async () => page;
    await openPr();
    tab(/Files/);
    await screen.findByText("first");
    const memory = prMemory(mock.client as unknown as ReinClient);
    const place = prPlace(null, "acct_1", repo, 7);
    await waitFor(() => expect(memory.detail(place)?.diff?.files).toHaveLength(1));

    forge.diff = async () => {
      throw new ReinRequestError(protoError("forbidden", "no access to the files"));
    };
    vi.mocked(pushToast).mockClear();
    await usable("Load more files");
    fireEvent.click(button("Load more files"));
    expect(await screen.findByText(/no access to the files/)).toBeTruthy();
    expect(screen.queryByText("first")).toBeNull();
    expect(memory.detail(place)?.diff ?? null).toBeNull();
    // It is said in their place, with a Retry, and not over it as well.
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("holds a merge until every review was read, says why, and reads them again", async () => {
    let partial = true;
    const answer = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      const body = await answer(request);
      if (body.type === "forge_prs") {
        for (const pr of body.prs) Object.assign(pr, { review: "approved" });
        if (partial) for (const pr of body.prs) pr.reviews_incomplete = true;
      }
      if (body.type === "forge_pr" && partial) body.pr.summary.reviews_incomplete = true;
      return body;
    });
    render(<PullRequestsPage />);
    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    expect(row.querySelector(".q-pr-review")?.textContent).toBe("Review unknown");
    fireEvent.click(row);
    await screen.findByText(/1 commit ·/);

    // What needs no approval goes on.
    await usable("Approve");
    await usable("Close");
    expect(button("Squash and merge").disabled).toBe(true);
    expect(screen.getByText(/cannot tell whether an approval still stands/)).toBeTruthy();
    expect(screen.getByText(/The verdict is unknown/)).toBeTruthy();
    expect(screen.queryByText("No reviews yet.")).toBeNull();

    partial = false;
    fireEvent.click(screen.getAllByRole("button", { name: "Retry" })[0] as HTMLElement);
    await usable("Squash and merge");
    expect(screen.queryByText(/The verdict is unknown/)).toBeNull();
    expect(sent("forge_act_on_pr")).toHaveLength(0);
  });

  it("does not take a remembered diff onto another base, not even when its read fails", async () => {
    await openPr();
    tab(/Files/);
    await screen.findByText("first");
    cleanup();

    forge.base = "next";
    const go = hold("forge_get_pr_diff");
    await openPr();
    await screen.findByRole("button", { name: "Approve" });
    await settle();
    expect(button("Approve").disabled).toBe(true);
    tab(/Files/);
    expect(screen.getByText("first")).toBeTruthy();

    forge.fail = "forge_get_pr_diff";
    await go();
    expect(await screen.findByText("The diff did not load")).toBeTruthy();
    expect(screen.queryByText("first")).toBeNull();
  });

  it("keeps nothing of the old client for a new one, and sends nothing by a shortcut", async () => {
    await openPr();
    const box = await screen.findByLabelText<HTMLTextAreaElement>("Comment on #7");
    fireEvent.change(box, { target: { value: "Half a thought" } });
    await usable("Comment");

    const go = hold("forge_get_pr");
    const next = { ...mock.client };
    await act(async () => {
      mock.inUse.client = next;
      for (const listener of [...mock.clientListeners, ...mock.storeListeners]) listener();
    });
    const place = prPlace(null, "acct_1", repo, 7);
    expect(prMemory(next as unknown as ReinClient).detail(place)).toBeNull();
    // The page and its words stay; nothing goes out until it was read again.
    expect(screen.getByLabelText("Comment on #7")).toBe(box);
    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
    await settle();
    expect(requestsOfType("forge_comment")).toBe(0);
    expect(box.value).toBe("Half a thought");

    await go();
    await usable("Comment");
    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(requestsOfType("forge_comment")).toBe(1));
  });

  it("neither replies to remembered threads nor re-runs remembered checks", async () => {
    await openPr();
    fireEvent.click(await screen.findByRole("button", { name: "Reply" }));
    fireEvent.change(screen.getByLabelText("Reply to a.ts"), { target: { value: "Yes" } });
    await usable("Send reply");
    await usable("Re-run failed");
    cleanup();

    const comments = hold("forge_list_pr_comments");
    const checks = hold("forge_list_checks");
    await openPr();
    await settle();
    expect(button("Send reply").disabled).toBe(true);
    expect(button("Re-run failed").disabled).toBe(true);
    await comments();
    await usable("Send reply");
    expect(button("Re-run failed").disabled).toBe(true);
    await checks();
    await usable("Re-run failed");
  });

  it("re-runs the checks of the commit on screen, or says that another one may run", async () => {
    const newest = () => screen.queryAllByText(/newest commit, which can be newer than abc123/);
    await openPr();
    await usable("Re-run failed");
    expect(newest()).toEqual([]);
    fireEvent.click(button("Re-run failed"));
    await waitFor(() =>
      expect(sent("forge_rerun_checks")).toMatchObject([{ number: 7, expected_head: "abc123" }]),
    );
    cleanup();
    resetPrMemory();
    mock.client.request.mockClear();

    // A daemon from before it could be told a commit: none is sent, and it is said.
    forge.atHead = false;
    await openPr();
    await usable("Re-run failed");
    expect(newest().length).toBeGreaterThan(0);
    fireEvent.click(button("Re-run failed"));
    await waitFor(() => expect(sent("forge_rerun_checks")).toHaveLength(1));
    expect(sent("forge_rerun_checks")[0]).not.toHaveProperty("expected_head");
  });

  it("re-runs no checks of another commit", async () => {
    forge.checksHead = "9999999";
    await openPr();
    await screen.findByRole("button", { name: "Re-run failed" });
    await settle();
    expect(button("Re-run failed").disabled).toBe(true);
  });

  it("forgets the repository when access is refused while loading more", async () => {
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    let refuse = false;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      const body = await served(request);
      if (request.type !== "forge_list_prs" || body.type !== "forge_prs") return body;
      if (refuse) throw new ReinRequestError(protoError("forbidden", "no access"));
      return { ...body, has_more: true };
    });
    await openPr();
    fireEvent.click(button("Pull requests"));
    await usable("Load more");
    const place = prPlace(null, "acct_1", repo, 7);
    const memory = prMemory(mock.client as unknown as ReinClient);
    expect(memory.detail(place)).not.toBeNull();

    refuse = true;
    fireEvent.click(button("Load more"));
    expect(await screen.findByText("no access")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Fix the widget/ })).toBeNull();
    expect(memory.detail(place)).toBeNull();
    cleanup();
    hold("forge_list_prs");
    render(<PullRequestsPage />);
    await settle();
    expect(screen.queryByRole("button", { name: /Fix the widget/ })).toBeNull();
  });

  const replaceClient = async () => {
    const next = { ...mock.client };
    await act(async () => {
      mock.inUse.client = next;
      for (const listener of [...mock.clientListeners, ...mock.storeListeners]) listener();
    });
  };
  const badge = () => document.querySelector(".q-pr-meta .q-badge")?.textContent;

  it("takes nothing of an old client's late answer but that there is something to read", async () => {
    await openPr();
    await usable("Close");
    const answer = hold("forge_act_on_pr");
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      const body = await served(request);
      if (request.type !== "forge_act_on_pr") return body;
      const read = await mock.defaultRequest({ ...request, type: "forge_get_pr" } as ClientRequest);
      if (read.type !== "forge_pr") throw new Error(read.type);
      Object.assign(read.pr.summary, { state: "closed" });
      return { type: "forge_pr_acted", pr: read.pr };
    });
    fireEvent.click(button("Close"));
    await waitFor(() => expect(requestsOfType("forge_act_on_pr")).toBe(1));

    const go = hold("forge_get_pr");
    await replaceClient();
    await answer();
    expect(badge()).not.toBe("Closed");
    expect(button("Hand PR to agent").disabled).toBe(true);
    await go();
    await waitFor(() => expect(badge()).toBe("Open"));
  });

  it("holds a re-run and an approval once pushed checks name a newer commit", async () => {
    await openPr();
    await usable("Re-run failed");
    await usable("Approve");
    hold("forge_list_checks");
    hold("forge_get_pr");
    act(() => {
      for (const listener of [...mock.state.listeners]) {
        listener({
          event: {
            type: "forge_checks_updated",
            repo,
            number: 7,
            checks: {
              ...mock.checksPayload(repo),
              head_sha: "def456",
              failed: 1,
              rerun: { supported: true, reason: null },
            },
          },
        });
      }
    });
    await waitFor(() => expect(button("Approve").disabled).toBe(true));
    for (const rerun of screen.queryAllByRole<HTMLButtonElement>("button", {
      name: "Re-run failed",
    })) {
      expect(rerun.disabled).toBe(true);
    }
  });

  /** Somebody pushes, and the page hears of it from the checks its computer watches. */
  const push = (head: string) => {
    Object.assign(forge, { head, checksHead: head });
    act(() => {
      for (const listener of [...mock.state.listeners]) {
        listener({
          event: {
            type: "forge_checks_updated",
            repo,
            number: 7,
            checks: {
              ...mock.checksPayload(repo),
              head_sha: head,
              state: "failing",
              failed: 1,
              rerun: { supported: true, reason: null },
            },
          },
        });
      }
    });
  };
  const allUsable = async () => {
    for (const name of ["Approve", "Squash and merge", "Close", "Re-run failed"]) {
      await usable(name);
    }
  };

  it("gives every action back over the new commits, each time somebody pushes", async () => {
    await openPr();
    await allUsable();
    push("def456");
    await screen.findByRole("button", { name: "Show them" });
    // Once more before anybody looked, and again after.
    push("fed7890");
    fireEvent.click(await screen.findByRole("button", { name: "Show them" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Show them" })).toBeNull());
    await allUsable();
    push("bbb2222");
    fireEvent.click(await screen.findByRole("button", { name: "Show them" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Show them" })).toBeNull());
    await allUsable();
    fireEvent.click(button("Approve"));
    await waitFor(() => expect(sent("forge_act_on_pr")).toMatchObject([{ head_sha: "bbb2222" }]));
  });

  it("re-runs nothing for a commit that came while the button was down", async () => {
    await openPr();
    await usable("Re-run failed");
    const pressed = button("Re-run failed");
    fireEvent.pointerDown(pressed);
    push("def456");
    // Another finger has the new commits shown: until then every action is held.
    fireEvent.click(await screen.findByRole("button", { name: "Show them" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Show them" })).toBeNull());
    await usable("Re-run failed");
    fireEvent.click(button("Re-run failed"), { detail: 1 });
    fireEvent.pointerCancel(pressed);
    await settle();
    expect(sent("forge_rerun_checks")).toEqual([]);
    // Pressed again, it is about what is shown now.
    fireEvent.click(button("Re-run failed"));
    await waitFor(() => expect(sent("forge_rerun_checks")).toHaveLength(1));
  });

  it("re-runs nothing when other checks failed while the button was down", async () => {
    const failing = (name: string) =>
      act(() => {
        const checks = mock.checksPayload(repo);
        for (const listener of [...mock.state.listeners]) {
          listener({
            event: {
              type: "forge_checks_updated",
              repo,
              number: 7,
              checks: {
                ...checks,
                state: "failing",
                failed: 1,
                checks: checks.checks.map((check) => ({ ...check, name, status: "failure" })),
                rerun: { supported: true, reason: null, at_head: true },
              },
            },
          });
        }
      });
    await openPr();
    failing("lint");
    await screen.findAllByText("lint");
    await usable("Re-run failed");
    const pressed = button("Re-run failed");
    fireEvent.keyDown(pressed, { key: " " });
    failing("deploy");
    expect(screen.getAllByText("deploy").length).toBeGreaterThan(0);
    expect(button("Re-run failed")).toBe(pressed);
    fireEvent.click(pressed, { detail: 0 });
    await settle();
    expect(sent("forge_rerun_checks")).toEqual([]);
  });

  it("asks once about checks that stay at another commit, and holds only the re-run", async () => {
    forge.checksHead = "9999999";
    await openPr();
    await waitFor(() => expect(requestsOfType("forge_list_checks")).toBe(2));
    await usable("Approve");
    await usable("Squash and merge");
    await settle();
    expect(button("Re-run failed").disabled).toBe(true);
    expect(requestsOfType("forge_get_pr")).toBe(2);
    expect(requestsOfType("forge_list_checks")).toBe(2);
    // They catch up by themselves.
    push("abc123");
    await usable("Re-run failed");
  });

  it("asks no more than once for each part of a pull request nobody pushed to", async () => {
    await openPr();
    await allUsable();
    await settle();
    for (const type of ["forge_get_pr", "forge_get_pr_diff", "forge_list_checks"]) {
      expect(requestsOfType(type), type).toBe(1);
    }
  });

  it("decides over the files it has when the same commit's cannot be read again", async () => {
    await openPr();
    await usable("Approve");
    push("def456");
    const show = await screen.findByRole("button", { name: "Show them" });
    // The push is taken back before anybody looked.
    Object.assign(forge, { head: "abc123", checksHead: "abc123", fail: "forge_get_pr_diff" });
    fireEvent.click(show);
    await waitFor(() => expect(requestsOfType("forge_get_pr_diff")).toBe(2));
    await usable("Approve");
    tab(/Files/);
    expect(screen.getByText("first")).toBeTruthy();
  });

  it("reads everything again after a refusal and a reconnect, and nothing spins on", async () => {
    await openPr();
    const comments = hold("forge_list_pr_comments");
    const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
    let refuse = true;
    mock.client.request.mockImplementation(async (request: ClientRequest) => {
      if (refuse && request.type === "forge_get_pr") {
        throw new ReinRequestError(protoError("forbidden", "no access"));
      }
      return served(request);
    });
    // The state is asked for again; the conversation is still on its way then.
    act(() => endPrWrite(prPlace(null, "acct_1", repo, 7), "act", { read: ["pr"] }));
    await screen.findByText("This pull request did not load");
    await comments();

    // Turned to another layout meanwhile, the page brings no title back.
    mock.state.ui.route = { kind: "placeholder", surface: "pulls" };
    cleanup();
    render(<PullRequestsPage />);
    await screen.findByText("This pull request did not load");
    expect(screen.queryByRole("heading", { name: /Fix the widget/ })).toBeNull();

    refuse = false;
    await reconnect();
    expect(await screen.findByRole("heading", { name: /Fix the widget/ })).toBeTruthy();
    expect(await screen.findByLabelText("Comment on #7")).toBeTruthy();
    tab(/Commits/);
    expect(await screen.findByText("No commits")).toBeTruthy();
  });

  describe("words that lost their place", () => {
    const kept = () => screen.findByRole("region", { name: "Text you have not sent" });
    const refuse = { on: false };

    beforeEach(() => {
      refuse.on = false;
      const served = mock.client.request.getMockImplementation() ?? mock.defaultRequest;
      mock.client.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "forge_get_pr" && refuse.on) {
          throw new ReinRequestError(protoError("forbidden", "no access"));
        }
        if (request.type === "forge_get_pr_review_tools") {
          if (forge.fail === request.type) throw new Error("no tools");
          return {
            type: "forge_pr_review_tools",
            tools: {
              repo,
              number: 7,
              head_sha: forge.head,
              subjects: [],
              requested_reviewers: [],
              can_request_reviewers: false,
              can_label: false,
              verdicts: ["comment"],
              resolvable_threads: [],
              reopenable_threads: [],
            },
          };
        }
        const body = await served(request);
        if (body.type !== "forge_accounts") return body;
        return {
          ...body,
          capabilities: [
            {
              ...withActions,
              capabilities: {
                ...withActions.capabilities,
                pull_request_actions: false,
                pull_request_review: true,
              },
            },
          ],
        };
      });
    });

    /** Types on line 2 of a.ts, without adding it to the review. */
    const writeOnLine = async () => {
      await openPr();
      tab(/Files/);
      fireEvent.click(await screen.findByRole("button", { name: "Comment on line 2" }));
      fireEvent.change(screen.getByRole("textbox", { name: "Comment on line 2" }), {
        target: { value: "Half a thought" },
      });
    };

    it("lists a comment of a commit that is gone, and puts it on no other line", async () => {
      await writeOnLine();
      cleanup();
      forge.head = "def456";
      forge.checksHead = "def456";
      await openPr();
      tab(/Files/);
      await screen.findByText("first");
      const list = await kept();
      expect(list.textContent).toContain("Half a thought");
      expect(list.textContent).toContain("a.ts:2");
      expect(screen.queryByRole("textbox", { name: "Comment on line 2" })).toBeNull();

      fireEvent.click(screen.getByRole("button", { name: "Discard" }));
      expect(screen.queryByText("Half a thought")).toBeNull();
    });

    it("takes comments on lines again once the connection is back", async () => {
      forge.fail = "forge_get_pr_review_tools";
      await openPr();
      tab(/Files/);
      await screen.findByText("first");
      expect(screen.queryByRole("button", { name: "Comment on line 2" })).toBeNull();
      forge.fail = null;
      await reconnect();
      expect(await screen.findByRole("button", { name: "Comment on line 2" })).toBeTruthy();
    });

    it("lists a reply whose conversation is gone", async () => {
      await openPr();
      fireEvent.click(await screen.findByRole("button", { name: "Reply" }));
      fireEvent.change(screen.getByLabelText("Reply to a.ts"), { target: { value: "Still so?" } });
      cleanup();
      forge.threads = [];
      await openPr();
      expect((await kept()).textContent).toContain("Still so?");
    });

    it("shows the words alone after a refusal, and has them back on their line", async () => {
      await writeOnLine();
      cleanup();
      refuse.on = true;
      render(<PullRequestsPage />);
      fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
      expect((await kept()).textContent).toContain("Half a thought");
      const page = document.body.textContent ?? "";
      for (const secret of ["a.ts", "Fix the widget", "alice/fix"]) {
        expect(page).not.toContain(secret);
      }

      refuse.on = false;
      fireEvent.click(screen.getByRole("button", { name: "Retry" }));
      await screen.findByText(/1 commit ·/);
      tab(/Files/);
      const box = await screen.findByRole<HTMLTextAreaElement>("textbox", {
        name: "Comment on line 2",
      });
      expect(box.value).toBe("Half a thought");
      expect(screen.queryByRole("region", { name: "Text you have not sent" })).toBeNull();
    });
  });
});
