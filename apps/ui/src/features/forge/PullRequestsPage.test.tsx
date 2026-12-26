// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { savePromptModel } from "@/features/text-generation/promptModel";
import type {
  ClientRequest,
  ForgeCapabilityEntry,
  ForgeChecks,
  ForgeRepoRef,
  ResponseBody,
} from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const mock = vi.hoisted(() => {
  const state = {
    threads: {},
    connection: { status: "ready" },
    focus: "local",
    machines: {},
    elsewhere: {},
    hosts: {},
    ui: { theme: "light" },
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
  return { state, client, defaultRequest, checksPayload };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => mock.client,
  connectedMachines: () => ["local"],
  resolvedTheme: () => "light",
  pushToast: vi.fn(),
  navigate: vi.fn(),
  openThread: vi.fn(),
}));

import { PullRequestsPage } from "./PullRequestsPage";
import { reloadGuides } from "./review/guideStore";
import { ACCOUNTS_KEY, accountChoiceKey, parseAccountChoices } from "./route/account";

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
  mock.client.request.mockReset();
  mock.client.request.mockImplementation(mock.defaultRequest);
  window.history.replaceState({}, "", "/");
});

/** Renders the list, opens #7 and waits for its header. */
async function openPr() {
  render(<PullRequestsPage />);
  fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
  await screen.findByRole("heading", { name: /Fix the widget/ });
}

function requestsOfType(type: string): number {
  return mock.client.request.mock.calls.filter(([request]) => request.type === type).length;
}

describe("PR list and links", () => {
  it("keeps the number on line 1 and the review signal on line 2", async () => {
    render(<PullRequestsPage />);
    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    expect(row.querySelector(".q-row-l1 .q-pr-num")?.textContent).toBe("#7");
    expect(row.querySelector(".q-row-l2 .q-pr-state")?.textContent).toBe("Open");
    expect(row.querySelector(".q-pr-signals .q-pr-review")?.textContent).toBe("Review requested");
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

    // While the tab loads again, the header and the checks stay on screen.
    expect(await screen.findByText("Loading commits…")).toBeTruthy();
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
      if (request.type === "forge_act_on_pr") {
        asked.push(request);
        closed = true;
        return {
          type: "forge_pr_acted",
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
        type: "forge_act_on_pr",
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
    await screen.findByRole("heading", { name: /Fix the widget/ });
    expect(screen.getByText(/alice が作成（3 時間前）/)).toBeTruthy();
    expect(screen.queryByText(/3h前/)).toBeNull();
  });

  it("words the list, its chips and the detail in Spanish, and keeps forge text as sent", async () => {
    await setLocalePreference("es");
    render(<PullRequestsPage />);

    expect(await screen.findByRole("heading", { name: "Pull requests" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Abiertos" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Por revisar" })).toBeTruthy();
    expect(await screen.findByText("Abierto")).toBeTruthy();
    expect(screen.getByText("Todas las comprobaciones superadas")).toBeTruthy();
    expect(screen.getByText("Revisión solicitada")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Actualizar pull requests" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Fix the widget/ }));
    await screen.findByRole("heading", { name: /Fix the widget/ });
    expect(screen.getByRole("tab", { name: /Conversación/ })).toBeTruthy();
    expect(screen.getByText(/1 commit ·/)).toBeTruthy();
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
