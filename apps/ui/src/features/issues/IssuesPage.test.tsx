// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { forgetAccountDrafts } from "@/features/forge/commentDrafts";
import type {
  ClientRequest,
  ForgeAccount,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeIssue,
  ForgeIssueCapabilities,
  ForgeRepoRef,
  ResponseBody,
  SavedIssueFilter,
} from "@/gen";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { type KeptHosts, resetKeptHostsForTests, setKeptHosts } from "@/lib/keptHost";
import { goBack } from "@/lib/platform/goBack";
import { formDrafts } from "@/lib/sideDrafts";

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

function issueCapabilities(
  overrides: Partial<ForgeIssueCapabilities> = {},
): ForgeIssueCapabilities {
  return {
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
    ...overrides,
  };
}

function account(overrides: Partial<ForgeAccount> = {}): ForgeAccount {
  return {
    account_id: "acct_1",
    forge: "github",
    base_url: "https://github.com",
    username: "alice",
    display_name: "Alice Example",
    scopes: [],
    source: "pat",
    created_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

function capabilityEntry(
  forge: ForgeCapabilityEntry["forge"],
  issues: ForgeIssueCapabilities,
): ForgeCapabilityEntry {
  return {
    forge,
    capabilities: {
      device_flow: false,
      review_threads: true,
      resolve_threads: true,
      nested_replies: true,
      inline_review_comments: true,
      checks: true,
      pipelines: false,
      diff_pagination: true,
      graphql: forge === "github",
      rerun_checks: false,
      conditional_poll: false,
      issues,
    },
  };
}

/** Linear's capabilities arrive in the response's own `linear` field. */
function linearCapabilities(overrides: Partial<ForgeIssueCapabilities> = {}): ForgeCapabilities {
  return {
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
    issues: issueCapabilities({
      write: false,
      labels: false,
      assignees: false,
      close_reason: false,
      mentioning_filter: false,
      ...overrides,
    }),
  };
}

const mock = vi.hoisted(() => {
  const state = {
    threads: {},
    connection: { status: "ready" },
    /** The computer in front, and its daemon's own host. */
    focus: null as string | null,
    localHostId: "host_local",
    /** Whether the client in use finished its handshake. */
    handshaken: true,
    ui: {
      selectedThreadId: "th_1",
      route: { kind: "inbox" } as { kind: string; surface?: string },
    },
    // The project list has been read; the page waits for it before listing.
    loaded: true,
    projects: [
      {
        id: "proj_1",
        host: "host_local",
        path: "/work/widget",
        name: "widget",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      },
    ],
    accounts: [] as unknown[],
    capabilities: [] as unknown[],
    linearCapabilities: null as ForgeCapabilities | null,
    repos: {} as Record<string, unknown>,
    mappings: [] as unknown[],
    linearAccounts: [] as unknown[],
    /** Whether the project has a Jira project; otherwise the daemon has no Jira. */
    jira: false,
    linked: false,
    commentsCursor: null as string | null,
    /** Repositories whose first page reports another page. */
    hasMore: {} as Record<string, boolean>,
    /** Blocks the second page until the test resolves it. */
    page2Gate: null as Promise<void> | null,
    /** Blocks one repository's first page, for a superseded listing. */
    page1Gate: null as { repo: string; account?: string; promise: Promise<void> } | null,
    /** Blocks a Linear listing's first page, for a superseded team. */
    linearPageGate: null as Promise<void> | null,
    /** A request type that fails, as a tracker that is briefly unreachable. */
    fail: null as string | null,
    /** Details that differ from the list row. */
    detailLabels: null as { name: string; color: string | null }[] | null,
    detailAssignees: null as { login: string; name: string | null }[] | null,
    /** Pull requests the detail reports, when not the fixture's one. */
    detailPulls: null as ForgeIssue["linked_pull_requests"] | null,
    /** Simulates an issue leaving the list after a write. */
    hideRow: false,
    /** Makes the next non-first page fail once, for a temporary tracker error. */
    failPage2: false,
    /** The tracker's state after the last update. */
    closed: false,
    /** Whether the read reported a repository no project owns. */
    readOnly: false,
    /** Labels the tracker stores on a new issue, when it drops some. */
    storedLabels: null as string[] | null,
    /** The daemon's saved filters; null is a daemon that keeps none. */
    filters: null as SavedIssueFilter[] | null,
  };
  const issue = (target: ForgeRepoRef, title = "Dark mode flickers"): ForgeIssue => ({
    summary: {
      repo: target,
      number: 12,
      title,
      state: "open",
      author: "alice",
      labels: [{ name: "bug", color: "d73a4a" }],
      assignees: [{ login: "bob", name: "Bob" }],
      comment_count: 1,
      updated_at: "2026-01-02T00:00:00Z",
      web_url: `${target.base_url}/${target.owner}/${target.repo}/issues/12`,
    },
    body: "The list flashes.",
    created_at: "2026-01-01T00:00:00Z",
    closed_at: null,
    close_reason: null,
    linked_pull_requests: [
      {
        number: 7,
        title: "Fix flicker",
        state: "open",
        web_url: `${target.base_url}/${target.owner}/${target.repo}/pull/7`,
      },
    ],
  });
  const defaultRequest = async (request: ClientRequest): Promise<ResponseBody> => {
    if (state.fail === request.type) {
      throw new Error(`${request.type} is briefly unavailable`);
    }
    switch (request.type) {
      case "forge_list_accounts":
        return {
          type: "forge_accounts",
          accounts: state.accounts as ForgeAccount[],
          capabilities: state.capabilities as ForgeCapabilityEntry[],
          // An older daemon omits the field rather than sending null.
          ...(state.linearCapabilities ? { linear: state.linearCapabilities } : {}),
        };
      case "jira_list_accounts":
        if (!state.jira) throw new Error("unknown request");
        return {
          type: "jira_accounts",
          accounts: [
            {
              account_id: "jira_1",
              site: "https://acme.atlassian.net",
              email: "alice@example.test",
              name: "Alice Example",
              created_at: "2026-01-01T00:00:00Z",
            },
          ],
          capabilities: {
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
        };
      case "jira_project_bindings":
        return {
          type: "jira_project_bindings",
          bindings: [
            {
              project_id: "proj_1",
              account_id: "jira_1",
              project: { id: "10000", key: "OPS", name: "Operations", service_desk: true },
            },
          ],
        };
      case "jira_list_issues":
        return {
          type: "jira_issues",
          issues: [
            {
              id: request.cursor === null ? "10001" : "10002",
              key: request.cursor === null ? "OPS-1" : "OPS-2",
              title: request.cursor === null ? "Printer is on fire" : "Older ticket",
              status_name: "To Do",
              status_category: "to_do",
              issue_type: "Task",
              site: "https://acme.atlassian.net",
              jira_project_id: "10000",
              project_key: "OPS",
              service_desk: true,
              author: "Bo Example",
              assignees: [],
              labels: [],
              updated_at: "2026-01-02T00:00:00Z",
              url: "https://acme.atlassian.net/browse/OPS-1",
            },
          ],
          next_cursor: request.cursor === null ? "page-2" : null,
          read_only: false,
        };
      case "linear_list_accounts":
        return {
          type: "linear_accounts",
          accounts: state.linearAccounts as never[],
        };
      case "linear_project_teams":
        return { type: "linear_project_teams", teams: state.mappings as never[] };
      case "linear_list_issues": {
        // The daemon resolves the project's team from its mapping, so the
        // response follows whatever team is mapped when the read lands.
        const mapped = (
          state.mappings as { team_id?: string; team_key?: string; team_name?: string }[]
        )[0];
        const teamId = mapped?.team_id ?? "team_1";
        const teamKey = mapped?.team_key ?? "ENG";
        if (request.cursor === null && state.linearPageGate) await state.linearPageGate;
        if (request.cursor !== null && state.page2Gate) await state.page2Gate;
        return {
          type: "linear_issues",
          issues:
            request.cursor === null
              ? [
                  {
                    id: `issue_${teamId}`,
                    identifier: teamId === "team_1" ? "ENG-1" : "OPS-2",
                    title: teamId === "team_1" ? "Rate limit the import" : "Operations queue",
                    state_name: "In Progress",
                    state_type: "started",
                    team_id: teamId,
                    team_key: teamKey,
                    assignees: ["Alice"],
                    labels: [],
                    updated_at: "2026-01-02T00:00:00Z",
                    url: `https://linear.app/acme/issue/${teamId === "team_1" ? "ENG-1" : "OPS-2"}`,
                  },
                ]
              : [
                  {
                    id: "iss_stale",
                    identifier: "ENG-99",
                    title: "Stale Linear page row",
                    state_name: "In Progress",
                    state_type: "started",
                    team_id: "team_1",
                    team_key: "ENG",
                    assignees: ["Alice"],
                    labels: [],
                    updated_at: "2026-01-02T00:00:00Z",
                    url: "https://linear.app/acme/issue/ENG-99",
                  },
                ],
          next_cursor: request.cursor === null ? "cur_1" : null,
          read_only: false,
        };
      }
      case "forge_detect_repo": {
        const detected = state.repos[request.workspace];
        return {
          type: "forge_repos",
          repos: detected
            ? [
                {
                  remote: "origin",
                  repo: detected as ForgeRepoRef,
                  url: "git@github.com:acme/widget.git",
                },
              ]
            : [],
        };
      }
      case "forge_list_issues": {
        if (
          request.page === 1 &&
          state.page1Gate &&
          state.page1Gate.repo === request.repo.repo &&
          (!state.page1Gate.account || state.page1Gate.account === request.account_id)
        ) {
          await state.page1Gate.promise;
        }
        if (request.page > 1 && state.page2Gate) await state.page2Gate;
        if (request.page > 1 && state.failPage2) {
          throw new Error("the tracker is briefly unavailable");
        }
        return {
          type: "forge_issues",
          issues:
            state.hideRow && request.page === 1
              ? []
              : [
                  request.page > 1
                    ? {
                        ...issue(request.repo, "Stale page row").summary,
                        number: 99,
                      }
                    : {
                        ...issue(request.repo).summary,
                        state: request.filter === "closed" ? "closed" : "open",
                      },
                ],
          page: request.page,
          has_more: request.page === 1 ? (state.hasMore[request.repo.repo] ?? false) : false,
          read_only: state.readOnly,
        };
      }
      case "forge_get_issue": {
        const detail = issue(request.repo);
        detail.summary.state = state.closed ? "closed" : "open";
        if (state.detailLabels) detail.summary.labels = state.detailLabels;
        if (state.detailAssignees) detail.summary.assignees = state.detailAssignees;
        if (state.detailPulls) detail.linked_pull_requests = state.detailPulls;
        return { type: "forge_issue", issue: detail, read_only: state.readOnly };
      }
      case "linear_get_issue": {
        const after = request.comments_after;
        return {
          type: "linear_issue",
          issue: {
            summary: {
              id: request.issue_id,
              identifier: "ENG-1",
              title: "Rate limit the import",
              state_name: "In Progress",
              state_type: "started",
              team_id: "team_1",
              team_key: "ENG",
              assignees: ["Alice"],
              labels: [],
              updated_at: "2026-01-02T00:00:00Z",
              url: "https://linear.app/acme/issue/ENG-1",
            },
            description: "Imports hammer the API.",
            created_at: "2026-01-01T00:00:00Z",
            comments: after
              ? [
                  {
                    id: "lc_2",
                    author: "Dave",
                    body: "Second page comment.",
                    created_at: "2026-01-04T00:00:00Z",
                    updated_at: null,
                  },
                ]
              : [
                  {
                    id: "lc_1",
                    author: "Carol",
                    body: "First page comment.",
                    created_at: "2026-01-03T00:00:00Z",
                    updated_at: null,
                  },
                ],
            comments_next_cursor: after ? null : "lc_2",
            linked_pull_requests: [],
          },
          read_only: state.readOnly,
        };
      }
      case "forge_list_issue_comments": {
        const more = request.cursor === null && state.commentsCursor !== null;
        return {
          type: "forge_issue_comments",
          page: {
            repo: request.repo,
            number: request.number,
            comments: [
              request.cursor
                ? {
                    comment_id: "c2",
                    author: "dave",
                    body: "Also on Linux.",
                    created_at: "2026-01-05T00:00:00Z",
                    updated_at: null,
                    web_url: null,
                  }
                : {
                    comment_id: "c1",
                    author: "carol",
                    body: "Reproduced.",
                    created_at: "2026-01-03T00:00:00Z",
                    updated_at: null,
                    web_url: null,
                  },
            ],
            has_more: more,
            next_cursor: more ? state.commentsCursor : null,
          },
        };
      }
      case "forge_update_issue": {
        const next = issue(request.repo, request.update.title ?? "Dark mode flickers");
        next.summary.state = request.update.state ?? "open";
        state.closed = next.summary.state === "closed";
        next.close_reason = request.update.close_reason ?? null;
        return { type: "forge_issue", issue: next, read_only: false };
      }
      case "forge_create_issue": {
        const created = issue(request.repo, request.issue.title);
        created.summary.number = 31;
        created.summary.labels = (state.storedLabels ?? request.issue.labels).map((name) => ({
          name,
          color: null,
        }));
        created.summary.assignees = request.issue.assignees.map((login) => ({
          login,
          name: null,
        }));
        return { type: "forge_issue", issue: created, read_only: false };
      }
      case "linear_create_issue":
        return {
          type: "linear_issue",
          issue: {
            summary: {
              id: "iss_new",
              identifier: "ENG-31",
              title: request.issue.title,
              state_name: "Todo",
              state_type: "unstarted",
              team_id: "team_1",
              team_key: "ENG",
              assignees: [],
              labels: [],
              updated_at: "2026-01-02T00:00:00Z",
              url: "https://linear.app/acme/issue/ENG-31",
            },
            description: request.issue.body,
            created_at: "2026-01-02T00:00:00Z",
            comments: [],
            comments_next_cursor: null,
            linked_pull_requests: [],
          },
          read_only: false,
        };
      case "list_issue_filters":
        if (!state.filters) throw new Error("the frame could not be read");
        return { type: "issue_filters", filters: state.filters };
      case "save_issue_filter": {
        const saved = {
          id: request.filter_id ?? "flt_new",
          name: request.name,
          filter: request.filter,
          query: request.query,
        };
        state.filters = [...(state.filters ?? []).filter((known) => known.id !== saved.id), saved];
        return { type: "issue_filters", filters: state.filters };
      }
      case "delete_issue_filter":
        state.filters = (state.filters ?? []).filter((known) => known.id !== request.filter_id);
        return { type: "issue_filters", filters: state.filters };
      case "forge_comment_issue":
        return {
          type: "forge_issue_comment_posted",
          comment: {
            comment_id: "c3",
            author: "alice",
            body: request.body,
            created_at: "2026-01-06T00:00:00Z",
            updated_at: null,
            web_url: null,
          },
        };
      case "list_thread_issues":
        return {
          type: "thread_issues",
          thread_id: request.thread_id,
          issues: state.linked
            ? [
                {
                  scope: { tracker: "forge", repo },
                  issue_id: "12",
                  account_id: "acct_1",
                  state: { tracker: "forge", issue: issue(repo).summary },
                  error: null,
                  identifier: null,
                  title: "Dark mode flickers",
                  linked_at: "2026-01-05T00:00:00Z",
                },
              ]
            : [],
        };
      case "link_issue":
        state.linked = true;
        return {
          type: "thread_issue",
          issue: {
            scope: request.scope,
            issue_id: request.issue_id,
            account_id: "acct_1",
            state: { tracker: "forge", issue: issue(repo).summary },
            error: null,
            identifier: null,
            title: "Dark mode flickers",
            linked_at: "2026-01-05T00:00:00Z",
          },
        };
      case "unlink_issue":
        state.linked = false;
        return { type: "ack" };
      default:
        return { type: "ack" };
    }
  };
  const request = vi.fn(defaultRequest);
  const ready = new Set<(info: { reconnected: boolean }) => void>();
  const ended = new Set<() => void>();
  const follow = <T,>(listeners: Set<T>, listener: T) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };
  const changed = new Set<() => void>();
  // One client, as the app keeps one per connection, until a test replaces it.
  const client = {
    request,
    onReady: (listener: (info: { reconnected: boolean }) => void) => follow(ready, listener),
    onSessionEnd: (listener: () => void) => follow(ended, listener),
  };
  const inUse = { client };
  return { state, defaultRequest, request, issue, client, inUse, ready, ended, changed, follow };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => mock.inUse.client,
  getState: () => mock.state,
  onClientChange: (listener: () => void) => mock.follow(mock.changed, listener),
  currentConnectionReady: () =>
    mock.state.handshaken ? { machineId: null, daemonMachineId: null } : null,
  pushToast: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@/features/projects/store", () => ({
  useProjects: (selector: (state: { projects: unknown[] }) => unknown) => selector(mock.state),
}));

import { pushToast } from "@/lib/store/appStore";
import { IssuesPage } from "./IssuesPage";
import { forgetIssueEdits } from "./issueEdits";
import { resetIssuesMemory } from "./pageMemory";
import { ISSUE_WRITE_TIMEOUT_MS } from "./press";
import { issueCapabilitiesFor, linearIssueRow } from "./store";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.issues);

function resetTracker(
  options: {
    projects?: typeof mock.state.projects;
    accounts?: ForgeAccount[];
    capabilities?: ForgeCapabilityEntry[];
    repos?: Record<string, ForgeRepoRef>;
    commentsCursor?: string | null;
    mappings?: unknown[];
    linearAccounts?: unknown[];
    hasMore?: Record<string, boolean>;
    detailLabels?: { name: string; color: string | null }[];
    detailAssignees?: { login: string; name: string | null }[];
    readOnly?: boolean;
    linearCapabilities?: ForgeCapabilities | null;
    fail?: string | null;
  } = {},
) {
  mock.state.projects = options.projects ?? [
    {
      id: "proj_1",
      host: "host_local",
      path: "/work/widget",
      name: "widget",
      created_at: "2026-01-01T00:00:00Z",
      git: true,
    },
  ];
  mock.state.accounts = options.accounts ?? [account()];
  mock.state.capabilities = options.capabilities ?? [
    capabilityEntry("github", issueCapabilities()),
  ];
  mock.state.linearCapabilities =
    "linearCapabilities" in options ? (options.linearCapabilities ?? null) : linearCapabilities();
  mock.state.repos = options.repos ?? { "/work/widget": repo };
  mock.state.commentsCursor = options.commentsCursor ?? null;
  mock.state.mappings = options.mappings ?? [];
  mock.state.linearAccounts = options.linearAccounts ?? [];
  mock.state.hasMore = options.hasMore ?? {};
  mock.state.page2Gate = null;
  mock.state.page1Gate = null;
  mock.state.linearPageGate = null;
  mock.state.connection = { status: "ready" };
  mock.state.focus = null;
  mock.state.localHostId = "host_local";
  mock.state.handshaken = true;
  mock.inUse.client = mock.client;
  mock.state.fail = options.fail ?? null;
  mock.state.linked = false;
  mock.state.detailLabels = options.detailLabels ?? null;
  mock.state.detailAssignees = options.detailAssignees ?? null;
  mock.state.detailPulls = null;
  mock.state.hideRow = false;
  mock.state.failPage2 = false;
  mock.state.closed = false;
  mock.state.readOnly = options.readOnly ?? false;
  mock.state.storedLabels = null;
  mock.state.filters = null;
  mock.state.jira = false;
}

beforeEach(() => {
  // Hidden projects and account choices are stored per browser; a test that
  // hides one must not change what the next test sees.
  window.localStorage.clear();
  resetIssuesMemory();
  mock.state.ui.route = { kind: "inbox" };
  mock.request.mockReset();
  mock.request.mockImplementation(mock.defaultRequest);
  resetTracker();
});

afterEach(() => {
  cleanup();
  for (const account of ["acct_1", "acct_2", "lin_1"]) {
    forgetAccountDrafts(account);
    forgetIssueEdits(account);
  }
  formDrafts.write(NEW_ISSUE, null);
});

/** Where the text of a new issue is kept. */
const NEW_ISSUE = ["new-issue", "host_local", "draft"];

/** `type` is sent and the app never hears how it went; the rest answers as before. */
function loseAnswerTo(type: ClientRequest["type"]) {
  mock.request.mockImplementation(async (request: ClientRequest) => {
    if (request.type === type) {
      throw new ReinRequestError(clientProto("internal", "requestTimeout"));
    }
    return mock.defaultRequest(request);
  });
}

function requestsOfType(type: string): ClientRequest[] {
  return mock.request.mock.calls
    .map(([value]) => value as ClientRequest)
    .filter((value) => value.type === type);
}

type View = { rerender: (ui: React.ReactNode) => void };

/** The connection's status changes, as the app store reports it. */
function setStatus(view: View, status: string) {
  mock.state.connection = { status };
  view.rerender(<IssuesPage />);
}

/** The daemon connection is gone, not only the path to it. */
function dropSession(view: View) {
  act(() => {
    for (const listener of [...mock.ended]) listener();
  });
  setStatus(view, "degraded");
}

/** A new daemon connection: online first, then its handshake is done. */
function reconnect(view: View) {
  setStatus(view, "ready");
  act(() => {
    for (const listener of [...mock.ready]) listener({ reconnected: true });
  });
}

async function openIssue() {
  render(<IssuesPage />);
  fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
  await screen.findByLabelText("Issue title");
}

describe("Issues on a phone", () => {
  const original = window.matchMedia;
  beforeEach(() => {
    window.matchMedia = ((query: string) => ({
      matches: /max-width/.test(query),
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    })) as unknown as typeof window.matchMedia;
  });
  afterEach(() => {
    window.matchMedia = original;
  });

  it("shows the list or the issue, never both, and keeps a comment draft on the way back", async () => {
    render(<IssuesPage />);
    const row = await screen.findByRole("button", { name: /Dark mode flickers/ });
    // Nothing chosen: no "Select an issue" under the list.
    expect(screen.queryByRole("heading", { name: "Select an issue" })).toBeNull();

    fireEvent.click(row);
    fireEvent.change(await screen.findByLabelText("New comment"), { target: { value: "On it" } });
    expect(screen.queryByRole("button", { name: /Dark mode flickers/ })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Issues" }));
    expect(screen.queryByRole("textbox", { name: "New comment" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Dark mode flickers/ }));
    expect(screen.getByLabelText<HTMLTextAreaElement>("New comment").value).toBe("On it");
  });

  it("returns from an issue to the list on Back, not to another page (ADR-260)", async () => {
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await screen.findByLabelText("New comment");

    act(() => expect(goBack()).toBe(true));
    expect(screen.queryByRole("textbox", { name: "New comment" })).toBeNull();
    expect(screen.getByRole("button", { name: /Dark mode flickers/ })).toBeTruthy();
  });
});

describe("the Issues page", () => {
  it("ends the skeleton on a cold offline launch that never lists projects", async () => {
    mock.state.loaded = false;
    mock.state.connection = { status: "offline" };
    mock.state.projects = [];
    mock.request.mockImplementation(async (request: ClientRequest) => {
      throw new Error(`${request.type}: not connected`);
    });
    try {
      render(<IssuesPage />);
      expect((await screen.findByRole("alert")).textContent).toContain("not connected");
      await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    } finally {
      mock.state.loaded = true;
    }
  });

  it("never mounts the empty state on a cold load while the project list arrives", async () => {
    const projects = mock.state.projects;
    mock.state.loaded = false;
    mock.state.projects = [];
    const sawEmpty: string[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.textContent?.includes("No issues to show")) sawEmpty.push("empty");
        }
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
    try {
      const { rerender } = render(<IssuesPage />);
      await act(async () => undefined);
      mock.state.projects = projects;
      mock.state.loaded = true;
      rerender(<IssuesPage />);
      expect(await screen.findByText("GitHub · alice")).toBeTruthy();
      await act(async () => undefined);
      expect(sawEmpty).toEqual([]);
    } finally {
      observer.disconnect();
      mock.state.loaded = true;
    }
  });

  it("shows the list skeleton, not the empty state, until the projects are read", async () => {
    mock.state.loaded = false;
    try {
      render(<IssuesPage />);
      const status = await screen.findByRole("status");
      await waitFor(() => expect(status.textContent).toBe("Reading trackers…"));
      // Nothing above the announcement holds it back or hides it.
      expect(status.closest('[aria-busy="true"]')).toBeNull();
      expect(status.closest(".q-skel-wait")).toBeNull();
      expect(document.querySelector('.q-skel-wait[aria-busy="true"] .q-issue-row')).not.toBeNull();
      expect(screen.queryByText("No issues to show")).toBeNull();
      expect(requestsOfType("forge_list_issues")).toHaveLength(0);
    } finally {
      mock.state.loaded = true;
    }
  });

  it("groups by tracker account and reads the project's repository with that account", async () => {
    render(<IssuesPage />);
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    expect(await screen.findByText("#12")).toBeTruthy();
    const list = requestsOfType("forge_list_issues");
    expect(list[0]).toMatchObject({
      filter: "open",
      page: 1,
      query: null,
      account_id: "acct_1",
    });
  });

  it("asks the tracker again when the filter changes", async () => {
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(screen.getByRole("radio", { name: "Closed" }));
    await waitFor(() => {
      expect(
        requestsOfType("forge_list_issues").some(
          (value) => value.type === "forge_list_issues" && value.filter === "closed",
        ),
      ).toBe(true);
    });
  });

  it("marks an issue read-only when no project owns the repository", async () => {
    resetTracker({ readOnly: true });
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    expect(
      await screen.findByText(
        "This project does not own the repository, so the issue is read-only.",
      ),
    ).toBeTruthy();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
    expect(screen.queryByRole("button", { name: "Comment" })).toBeNull();
  });

  it("says a Linear issue is read-only because its team is not on a project", async () => {
    resetTracker({
      readOnly: true,
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Rate limit the import/ }));
    expect(
      await screen.findByText(
        "This Linear team is not attached to a project, so its issues are read-only. Choose the team for a project in Settings → Source control.",
      ),
    ).toBeTruthy();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
  });

  it("opens the issue beside the list and saves an edited title", async () => {
    await openIssue();
    expect(await screen.findByText("Reproduced.")).toBeTruthy();
    const title = screen.getByLabelText("Issue title");
    fireEvent.change(title, { target: { value: "Dark mode flickers on load" } });
    fireEvent.blur(title);
    await waitFor(() => {
      expect(
        requestsOfType("forge_update_issue").some(
          (value) =>
            value.type === "forge_update_issue" &&
            value.update.title === "Dark mode flickers on load" &&
            value.account_id === "acct_1",
        ),
      ).toBe(true);
    });
  });

  it("keeps the comment draft after a title edit is saved", async () => {
    await openIssue();
    const comment = screen.getByLabelText("New comment");
    fireEvent.change(comment, { target: { value: "Still here after the edit" } });
    const title = screen.getByLabelText("Issue title");
    fireEvent.change(title, { target: { value: "Dark mode flickers on load" } });
    fireEvent.blur(title);
    await waitFor(() => expect(requestsOfType("forge_update_issue")).toHaveLength(1));
    // The pane stayed mounted, so the draft the person typed is untouched;
    // only the list behind it was refreshed.
    const draft = await screen.findByLabelText("New comment");
    expect((draft as HTMLTextAreaElement).value).toBe("Still here after the edit");
  });

  it("keeps an unsaved description when only the title is saved", async () => {
    await openIssue();
    const body = screen.getByLabelText<HTMLTextAreaElement>("Issue description");
    fireEvent.change(body, { target: { value: "A longer story" } });
    const title = screen.getByLabelText<HTMLInputElement>("Issue title");
    fireEvent.change(title, { target: { value: "  Dark mode flickers on load " } });
    fireEvent.blur(title);
    // The saved field shows what the tracker kept, the other one the edit.
    await waitFor(() => expect(title.value).toBe("Dark mode flickers on load"));
    expect(body.value).toBe("A longer story");
    expect(requestsOfType("forge_update_issue")).toMatchObject([{ update: { body: null } }]);
  });

  it("keeps an unsent comment across a visit elsewhere, until it is posted", async () => {
    await openIssue();
    fireEvent.change(screen.getByLabelText("New comment"), { target: { value: "Half a thought" } });
    cleanup();

    await openIssue();
    const comment = screen.getByLabelText<HTMLTextAreaElement>("New comment");
    expect(comment.value).toBe("Half a thought");
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(comment.value).toBe(""));
    cleanup();

    await openIssue();
    expect(screen.getByLabelText<HTMLTextAreaElement>("New comment").value).toBe("");
  });

  it.each([
    ["another comment", "Second"],
    ["one that starts the same", "Fixed another test"],
    ["an indented one", "    const x = 1;"],
  ])("keeps %s typed while a comment is on its way", async (_what, next) => {
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    await openIssue();
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_comment_issue") await answered;
      return mock.defaultRequest(request);
    });
    const comment = screen.getByLabelText<HTMLTextAreaElement>("New comment");
    fireEvent.change(comment, { target: { value: "Fix" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(requestsOfType("forge_comment_issue")).toHaveLength(1));
    // The posted words are gone, so what is typed now is another comment.
    expect(comment.value).toBe("");
    fireEvent.change(comment, { target: { value: next } });
    await act(async () => answer());
    await waitFor(() => expect(screen.getByRole("button", { name: "Comment" })).toBeTruthy());
    expect(comment.value).toBe(next);
    expect(requestsOfType("forge_comment_issue")).toMatchObject([{ body: "Fix" }]);
  });

  it("brings a comment back that was refused, before what was typed since", async () => {
    let refuse: () => void = () => undefined;
    const refused = new Promise<void>((_resolve, reject) => {
      refuse = () => reject(new Error("The tracker said no."));
    });
    await openIssue();
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_comment_issue") await refused;
      return mock.defaultRequest(request);
    });
    const comment = screen.getByLabelText<HTMLTextAreaElement>("New comment");
    fireEvent.change(comment, { target: { value: "First" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(comment.value).toBe(""));
    fireEvent.change(comment, { target: { value: "Second" } });
    await act(async () => refuse());
    await waitFor(() => expect(comment.value).toBe("First\n\nSecond"));
  });

  it("names a project whose repository no connected account serves", async () => {
    resetTracker({
      accounts: [
        account({
          account_id: "acct_gl",
          forge: "gitlab",
          base_url: "https://gitlab.com",
          username: "alice",
        }),
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText(/No GitHub account matches this repository/)).toBeTruthy();
    expect(requestsOfType("forge_list_issues")).toHaveLength(0);
  });

  it("reads no Linear source when the accounts response has no linear field", async () => {
    resetTracker({
      linearCapabilities: null,
      // A tracker that cannot answer the involvement filters must not offer
      // them, so the assertion below is about the missing Linear field rather
      // than GitHub's own capabilities.
      capabilities: [capabilityEntry("github", issueCapabilities({ mentioning_filter: false }))],
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    // The forge group proves accounts, repositories and mappings all
    // resolved; asserting before that only tested the loading state.
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    // No Linear group, row or comment box: without the capability field there
    // is no Linear source to read, so nothing Linear can be opened.
    expect(screen.queryByText("Linear · Acme")).toBeNull();
    expect(screen.queryByText("ENG-1")).toBeNull();
    expect(screen.queryByLabelText("New comment")).toBeNull();
    expect(screen.queryByRole("radio", { name: "Mentioning me" })).toBeNull();
    expect(mock.request.mock.calls.map(([value]) => (value as ClientRequest).type)).not.toContain(
      "linear_list_issues",
    );
  });

  it("keeps the forge groups when only the Linear account list fails", async () => {
    resetTracker({
      fail: "linear_list_accounts",
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    expect(await screen.findByText("linear_list_accounts is briefly unavailable")).toBeTruthy();
    // The forge list did load, so its projects are not "unmatched".
    expect(screen.queryByText(/No GitHub account matches this repository/)).toBeNull();
    expect(screen.queryByText("Linear · Acme")).toBeNull();
  });

  it("does not claim no account matches when the forge account load fails", async () => {
    resetTracker({ fail: "forge_list_accounts" });
    render(<IssuesPage />);
    expect(await screen.findByText("forge_list_accounts is briefly unavailable")).toBeTruthy();
    // Repository detection republishes the listing, which must not clear the
    // discovery error with its own (empty) state.
    await waitFor(() => expect(requestsOfType("forge_detect_repo")).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.getByText("forge_list_accounts is briefly unavailable")).toBeTruthy();
    expect(screen.queryByText(/account matches this repository/)).toBeNull();
    expect(requestsOfType("forge_list_issues")).toHaveLength(0);
  });

  it("lists Linear issues while a slow git workspace is still being probed", async () => {
    resetTracker({
      linearCapabilities: linearCapabilities({}),
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    mock.request.mockImplementation(async (request: ClientRequest) =>
      request.type === "forge_detect_repo"
        ? new Promise<ResponseBody>(() => undefined)
        : mock.defaultRequest(request),
    );
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    expect(await screen.findByRole("button", { name: /Rate limit the import/ })).toBeTruthy();
    // Remote detection is still running, so the list is not called empty and
    // no forge tracker has been asked yet.
    expect(screen.queryByText("No issues to show")).toBeNull();
    expect(requestsOfType("forge_list_issues")).toHaveLength(0);
  });

  it("keeps Linear's loaded pages and cursor when a slow GitHub remote is found", async () => {
    resetTracker({
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    let releaseDetect: () => void = () => undefined;
    const detected = new Promise<void>((resolve) => {
      releaseDetect = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_detect_repo") await detected;
      return mock.defaultRequest(request);
    });
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    expect(await screen.findByText("Stale Linear page row")).toBeTruthy();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Load more" })).toBeNull());

    await act(async () => releaseDetect());
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    // Linear's second page is still shown, its cursor is still spent (no Load
    // more comes back), and Linear's first page was not read again.
    expect(screen.getByText("Stale Linear page row")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
    const firstPages = requestsOfType("linear_list_issues").filter(
      (value) => value.type === "linear_list_issues" && value.cursor === null,
    );
    expect(firstPages).toHaveLength(1);
  });

  it("drives Linear's comment box and filters from the accounts response", async () => {
    resetTracker({
      linearCapabilities: linearCapabilities({ mentioning_filter: true }),
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Mentioning me" })).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: /Rate limit the import/ }));
    expect(await screen.findByLabelText("New comment")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Comment" })).toBeTruthy();
  });

  it("hides Linear's comment box and mention filter when the field says so", async () => {
    resetTracker({
      linearCapabilities: linearCapabilities({ comments: false, mentioning_filter: false }),
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    expect(screen.queryByRole("radio", { name: "Mentioning me" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: /Rate limit the import/ }));
    expect(await screen.findByRole("button", { name: /Link to this thread/ })).toBeTruthy();
    expect(screen.queryByLabelText("New comment")).toBeNull();
  });

  it("links the issue to the open thread and unlinks it again", async () => {
    await openIssue();
    fireEvent.click(screen.getByRole("button", { name: /Link to this thread/ }));
    await waitFor(() => expect(requestsOfType("link_issue")).toHaveLength(1));
    expect(await screen.findByRole("button", { name: /Unlink/ })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Unlink/ }));
    await waitFor(() => expect(requestsOfType("unlink_issue")).toHaveLength(1));
  });

  it("keeps rows and actions keyboard reachable", async () => {
    render(<IssuesPage />);
    const row = await screen.findByRole("button", { name: /Dark mode flickers/ });
    row.focus();
    expect(document.activeElement).toBe(row);
    expect(row.tagName).toBe("BUTTON");
    expect(screen.getByRole("radio", { name: "Open" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Projects" })).toBeTruthy();
  });

  describe("a change nobody knows the outcome of", () => {
    const reads = () => requestsOfType("forge_get_issue").length;

    it("is not called refused, and the comments are read before it can be posted again", async () => {
      await openIssue();
      loseAnswerTo("forge_comment_issue");
      vi.mocked(pushToast).mockClear();
      const before = reads();
      const box = screen.getByLabelText<HTMLTextAreaElement>("New comment");
      fireEvent.change(box, { target: { value: "Same here." } });
      fireEvent.click(screen.getByRole("button", { name: "Comment" }));
      await waitFor(() =>
        expect(pushToast).toHaveBeenCalledWith(
          expect.objectContaining({
            title: "Not confirmed",
            description: expect.stringContaining("may have been made"),
          }),
        ),
      );
      await waitFor(() => expect(reads()).toBe(before + 1));
      expect(box.value).toBe("Same here.");
      expect(requestsOfType("forge_comment_issue")).toHaveLength(1);
      // The tracker gets the time it needs, not an ordinary request's.
      const call = mock.request.mock.calls.find(
        ([request]) => request.type === "forge_comment_issue",
      ) as unknown[];
      expect(call[1]).toEqual({ timeoutMs: ISSUE_WRITE_TIMEOUT_MS });
    });

    it("is dropped from the unsaved text when the tracker turns out to have it", async () => {
      await openIssue();
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "forge_update_issue") {
          throw new ReinRequestError(clientProto("internal", "requestTimeout"));
        }
        const answer = await mock.defaultRequest(request);
        // It was made: the next read has the new title.
        return answer.type === "forge_issue"
          ? { ...answer, issue: mock.issue(repo, "Another title") }
          : answer;
      });
      const before = reads();
      const field = screen.getByLabelText<HTMLInputElement>("Issue title");
      fireEvent.change(field, { target: { value: "Another title" } });
      fireEvent.blur(field);
      await waitFor(() => expect(reads()).toBe(before + 1));
      await waitFor(() => expect(field.readOnly).toBe(false));
      expect(field.value).toBe("Another title");
      expect(screen.queryByText("Unsaved changes")).toBeNull();
      expect(formDrafts.list(["issue", "acct_1"])).toEqual([]);
    });
  });

  it("does not reopen an issue for a press that began on Close", async () => {
    await openIssue();
    const button = screen.getByRole("button", { name: "Close issue" });
    fireEvent.pointerDown(button, { pointerId: 7 });
    // Somebody closed it meanwhile, and the pane reads it again.
    mock.state.closed = true;
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_comment_issue") {
        throw new ReinRequestError(clientProto("internal", "requestTimeout"));
      }
      const answer = await mock.defaultRequest(request);
      if (answer.type === "forge_issue") answer.issue.summary.state = "closed";
      return answer;
    });
    fireEvent.change(screen.getByLabelText("New comment"), { target: { value: "Hm" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    const reopen = await screen.findByRole<HTMLButtonElement>("button", { name: "Reopen issue" });
    await waitFor(() => expect(reopen.disabled).toBe(false));
    fireEvent.click(reopen, { detail: 1 });
    expect(requestsOfType("forge_update_issue")).toHaveLength(0);
    // Pressed again, it does what it says.
    fireEvent.click(reopen);
    await waitFor(() => expect(requestsOfType("forge_update_issue")).toHaveLength(1));
  });

  it("loads the next page of comments through the provider continuation", async () => {
    resetTracker({ commentsCursor: "2" });
    await openIssue();
    expect(await screen.findByText("Reproduced.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Load more comments" }));
    expect(await screen.findByText("Also on Linux.")).toBeTruthy();
    expect(
      requestsOfType("forge_list_issue_comments").some(
        (value) => value.type === "forge_list_issue_comments" && value.cursor === "2",
      ),
    ).toBe(true);
  });

  it("keeps nothing of an issue whose next comments are refused", async () => {
    resetTracker({ commentsCursor: "2" });
    await openIssue();
    await screen.findByText("Reproduced.");
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_list_issue_comments") {
        throw new ReinRequestError(protoError("forbidden", "no access to the issue"));
      }
      return mock.defaultRequest(request);
    });
    fireEvent.click(screen.getByRole("button", { name: "Load more comments" }));
    expect((await screen.findByRole("alert")).textContent).toContain("no access to the issue");
    expect(screen.queryByText("Reproduced.")).toBeNull();
    expect(screen.queryByText("The list flashes.")).toBeNull();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
  });

  it("keeps the loaded comments through the read after a refused edit, and when it fails", async () => {
    resetTracker({ commentsCursor: "2" });
    await openIssue();
    fireEvent.click(await screen.findByRole("button", { name: "Load more comments" }));
    await screen.findByText("Also on Linux.");
    const refuse = (failing: string | null) =>
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "forge_update_issue") {
          throw new ReinRequestError(protoError("conflict", "Somebody changed the title."));
        }
        if (request.type === failing) throw new Error("the tracker is briefly unavailable");
        return mock.defaultRequest(request);
      });
    const reads = () => requestsOfType("forge_get_issue").length;
    const edit = (title: string) => {
      const field = screen.getByLabelText("Issue title");
      fireEvent.change(field, { target: { value: title } });
      fireEvent.blur(field);
    };
    refuse(null);
    const before = reads();
    edit("Mine");
    await waitFor(() => expect(reads()).toBe(before + 1));
    await waitFor(() => expect(screen.getByRole("article").getAttribute("aria-busy")).toBeNull());
    expect(screen.getByText("Reproduced.")).toBeTruthy();
    expect(screen.getByText("Also on Linux.")).toBeTruthy();

    refuse("forge_get_issue");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText(/briefly unavailable/)).toBeTruthy();
    expect(screen.getByText("Also on Linux.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
  });

  it("offers no reason or mentions filter where the tracker cannot honour them", async () => {
    const gitlabRepo: ForgeRepoRef = {
      forge: "gitlab",
      base_url: "https://gitlab.com",
      owner: "acme/widget",
      repo: "widget",
    };
    resetTracker({
      accounts: [
        account({
          account_id: "acct_gl",
          forge: "gitlab",
          base_url: "https://gitlab.com",
          username: "alice",
        }),
      ],
      capabilities: [
        capabilityEntry(
          "gitlab",
          issueCapabilities({ close_reason: false, mentioning_filter: false }),
        ),
      ],
      repos: { "/work/widget": gitlabRepo },
    });
    render(<IssuesPage />);
    await screen.findByText("#12");
    expect(screen.queryByRole("radio", { name: "Mentioning me" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Dark mode flickers/ }));
    await screen.findByLabelText("Issue title");
    expect(screen.queryByLabelText("Close reason")).toBeNull();
  });

  it("closes on GitLab, Gitea and Azure without sending a reason", async () => {
    for (const forge of ["gitlab", "gitea", "azure_devops"] as const) {
      mock.request.mockClear();
      cleanup();
      // Each is a computer of its own: the rows of the one before would be drawn first.
      resetIssuesMemory();
      const base =
        forge === "gitlab"
          ? "https://gitlab.com"
          : forge === "gitea"
            ? "https://gitea.com"
            : "https://dev.azure.com/acme";
      const target: ForgeRepoRef = {
        forge,
        base_url: base,
        owner: forge === "gitlab" ? "acme/widget" : "acme",
        repo: "widget",
      };
      resetTracker({
        accounts: [account({ account_id: `acct_${forge}`, forge, base_url: base })],
        capabilities: [capabilityEntry(forge, issueCapabilities({ close_reason: false }))],
        repos: { "/work/widget": target },
      });
      await openIssue();
      fireEvent.click(screen.getByRole("button", { name: "Close issue" }));
      await waitFor(() => {
        const updates = requestsOfType("forge_update_issue");
        expect(updates).toHaveLength(1);
        expect(updates[0]).toMatchObject({
          type: "forge_update_issue",
          account_id: `acct_${forge}`,
          update: { state: "closed", close_reason: null },
        });
      });
    }
  });

  it("names the issue a GitHub duplicate close duplicates", async () => {
    await openIssue();
    // Radix opens on pointer down, not click.
    fireEvent.pointerDown(screen.getByRole("combobox", { name: /Close reason/ }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("option", { name: "Duplicate" }));
    const picker = await screen.findByLabelText("Duplicate of issue number");
    fireEvent.change(picker, { target: { value: "9" } });
    fireEvent.click(screen.getByRole("button", { name: "Close issue" }));
    await waitFor(() => {
      const update = requestsOfType("forge_update_issue")[0];
      expect(update).toMatchObject({
        type: "forge_update_issue",
        update: {
          state: "closed",
          close_reason: "duplicate",
          duplicate_issue_id: 9,
        },
      });
    });
  });

  it("reads two accounts on the same forge through their own account", async () => {
    const secondRepo: ForgeRepoRef = {
      forge: "github",
      base_url: "https://github.example.test",
      owner: "acme",
      repo: "widget",
    };
    resetTracker({
      projects: [
        {
          id: "proj_1",
          host: "host_local",
          path: "/work/widget",
          name: "widget",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
        {
          id: "proj_2",
          host: "host_local",
          path: "/work/enterprise",
          name: "enterprise",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
      ],
      accounts: [
        account(),
        account({
          account_id: "acct_2",
          base_url: "https://github.example.test",
          username: "bob",
        }),
      ],
      capabilities: [capabilityEntry("github", issueCapabilities())],
      repos: { "/work/widget": repo, "/work/enterprise": secondRepo },
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    await screen.findByText("GitHub · bob");
    await waitFor(() => {
      const accounts = requestsOfType("forge_list_issues").map((value) =>
        value.type === "forge_list_issues" ? value.account_id : null,
      );
      expect(accounts).toEqual(expect.arrayContaining(["acct_1", "acct_2"]));
    });
  });
});

describe("accounts, filters and detail", () => {
  it("reads one project through the same-host account the person picks", async () => {
    resetTracker({
      accounts: [
        account(),
        account({ account_id: "acct_2", username: "bob", display_name: "Bob Example" }),
      ],
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");

    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "bob" }));
    expect(await screen.findByText("GitHub · bob")).toBeTruthy();
    await waitFor(() => {
      const list = requestsOfType("forge_list_issues");
      expect(list[list.length - 1]).toMatchObject({
        type: "forge_list_issues",
        account_id: "acct_2",
      });
    });

    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await screen.findByLabelText("Issue title");
    expect(requestsOfType("forge_get_issue")[0]).toMatchObject({ account_id: "acct_2" });
    expect(requestsOfType("forge_list_issue_comments")[0]).toMatchObject({
      account_id: "acct_2",
    });

    const comment = screen.getByLabelText("New comment");
    fireEvent.change(comment, { target: { value: "On it." } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() =>
      expect(requestsOfType("forge_comment_issue")[0]).toMatchObject({ account_id: "acct_2" }),
    );

    const title = screen.getByLabelText("Issue title");
    fireEvent.change(title, { target: { value: "Dark mode flickers on load" } });
    fireEvent.blur(title);
    await waitFor(() =>
      expect(requestsOfType("forge_update_issue")[0]).toMatchObject({ account_id: "acct_2" }),
    );

    fireEvent.click(await screen.findByRole("button", { name: /Link to this thread/ }));
    await waitFor(() =>
      expect(requestsOfType("link_issue")[0]).toMatchObject({ account_id: "acct_2" }),
    );
  });

  it("does not clear the list when the same filter is chosen again", async () => {
    render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.click(screen.getByRole("radio", { name: "Closed" }));
    await waitFor(() =>
      expect(
        requestsOfType("forge_list_issues").some(
          (value) => value.type === "forge_list_issues" && value.filter === "closed",
        ),
      ).toBe(true),
    );
    expect(await screen.findByText("#12")).toBeTruthy();
    fireEvent.click(screen.getByRole("radio", { name: "Closed" }));
    expect(screen.getByText("#12")).toBeTruthy();
    expect(
      requestsOfType("forge_list_issues").filter(
        (value) => value.type === "forge_list_issues" && value.filter === "closed",
      ),
    ).toHaveLength(1);
  });

  it("keeps comment and reopen actions after the issue leaves the list", async () => {
    await openIssue();
    mock.state.hideRow = true;
    fireEvent.click(screen.getByRole("button", { name: "Close issue" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Reopen issue" })).toBeTruthy());
    expect(screen.getByLabelText("New comment")).toBeTruthy();
  });

  it("renders labels and assignees from the fetched detail", async () => {
    resetTracker({
      detailLabels: [{ name: "detail-only-label", color: null }],
      detailAssignees: [{ login: "carol-detail", name: null }],
    });
    await openIssue();
    expect(await screen.findByText("detail-only-label")).toBeTruthy();
    expect(screen.getByText("carol-detail")).toBeTruthy();
    expect(screen.queryByText("d73a4a")).toBeNull();
  });

  it("lists two linked pull requests that share a number", async () => {
    mock.state.detailPulls = [
      {
        number: 7,
        title: "Fix flicker in the API",
        state: "open",
        web_url: "https://github.com/acme/api/pull/7",
      },
      {
        number: 7,
        title: "Fix flicker in the web client",
        state: "open",
        web_url: "https://github.com/acme/web/pull/7",
      },
    ];
    const duplicateKey = vi.spyOn(console, "error").mockImplementation(() => undefined);
    await openIssue();
    expect(await screen.findByText("Fix flicker in the API")).toBeTruthy();
    expect(screen.getByText("Fix flicker in the web client")).toBeTruthy();
    // Keying by the provider number would collapse or duplicate the row.
    expect(duplicateKey.mock.calls.some((call) => String(call[0]).includes("same key"))).toBe(
      false,
    );
    duplicateKey.mockRestore();
  });

  it("names Bitbucket Cloud's removed tracker per project and reads nothing", async () => {
    const bitbucketRepo: ForgeRepoRef = {
      forge: "bitbucket",
      base_url: "https://bitbucket.org",
      owner: "acme",
      repo: "widget",
    };
    resetTracker({
      accounts: [
        account({ account_id: "acct_bb", forge: "bitbucket", base_url: bitbucketRepo.base_url }),
      ],
      capabilities: [
        capabilityEntry("bitbucket", {
          ...issueCapabilities(),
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
        }),
      ],
      repos: { "/work/widget": bitbucketRepo },
    });
    render(<IssuesPage />);
    expect(await screen.findByText(/Bitbucket Cloud has no issue API/)).toBeTruthy();
    expect(screen.getByText(/pull requests only/)).toBeTruthy();
    expect(requestsOfType("forge_list_issues")).toHaveLength(0);
  });

  it("shows Bitbucket's one note when no account serves the project", async () => {
    const bitbucketRepo: ForgeRepoRef = {
      forge: "bitbucket",
      base_url: "https://bitbucket.org",
      owner: "acme",
      repo: "widget",
    };
    resetTracker({
      accounts: [],
      capabilities: [capabilityEntry("bitbucket", issueCapabilities({ read: false }))],
      repos: { "/work/widget": bitbucketRepo },
    });
    render(<IssuesPage />);
    expect(await screen.findByText(/Bitbucket Cloud has no issue API/)).toBeTruthy();
    // The removed tracker is already explained; "no account matches" would
    // be a second, misleading note for the same project.
    expect(screen.queryByText(/No Bitbucket account matches this repository/)).toBeNull();
    expect(screen.queryByText(/account matches this repository/)).toBeNull();
  });
});

describe("issue paging", () => {
  it("stores Linear's cursor from page one and uses it for Load more", async () => {
    resetTracker({
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    await waitFor(() => {
      expect(
        requestsOfType("linear_list_issues").some(
          (value) => value.type === "linear_list_issues" && value.cursor === "cur_1",
        ),
      ).toBe(true);
    });
    // The exhausted Linear source is skipped, so the button is gone.
    await waitFor(() => expect(screen.queryByRole("button", { name: "Load more" })).toBeNull());
  });

  it("does not page a source that reported no more rows", async () => {
    resetTracker({
      projects: [
        {
          id: "proj_1",
          host: "host_local",
          path: "/work/widget",
          name: "widget",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
        {
          id: "proj_2",
          host: "host_local",
          path: "/work/other",
          name: "other",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
      ],
      repos: {
        "/work/widget": repo,
        "/work/other": { ...repo, repo: "other" },
      },
      hasMore: { widget: false, other: true },
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    await waitFor(() => {
      const pages = requestsOfType("forge_list_issues").filter(
        (value) => value.type === "forge_list_issues" && value.page === 2,
      );
      expect(pages).toHaveLength(1);
      expect(pages[0]).toMatchObject({ repo: { repo: "other" } });
    });
  });

  it("closes the open issue of a repository that is refused on Load more", async () => {
    resetTracker({ hasMore: { widget: true } });
    await openIssue();
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_list_issues" && request.page === 2) {
        throw new ReinRequestError(protoError("forbidden", "No access."));
      }
      return mock.defaultRequest(request);
    });
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    expect(await screen.findByText("No access.")).toBeTruthy();
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
  });

  it("drops a page that arrives after the search changed", async () => {
    resetTracker({ hasMore: { widget: true } });
    let release = () => {};
    mock.state.page2Gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    const input = screen.getByRole("textbox", { name: "Search issues" });
    fireEvent.change(input, { target: { value: "flashes" } });
    fireEvent.submit(input.closest("form") as HTMLFormElement);
    await waitFor(() => {
      expect(
        requestsOfType("forge_list_issues").some(
          (value) => value.type === "forge_list_issues" && value.query === "flashes",
        ),
      ).toBe(true);
    });
    release();
    await waitFor(() => expect(screen.queryByText("Stale page row")).toBeNull());
  });

  it("keeps Load more when a page fails temporarily", async () => {
    resetTracker({ hasMore: { widget: true } });
    mock.state.failPage2 = true;
    render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    expect(await screen.findByText("the tracker is briefly unavailable")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Load more" })).toBeTruthy();

    // The same page can be tried again once the tracker answers.
    mock.state.failPage2 = false;
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    expect(await screen.findByText("Stale page row")).toBeTruthy();
  });

  it("takes a repository's rows away when its next page is refused", async () => {
    resetTracker({ hasMore: { widget: true } });
    render(<IssuesPage />);
    await screen.findByText("#12");
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_list_issues") {
        throw new ReinRequestError(protoError("not_found", "no such repository"));
      }
      return mock.defaultRequest(request);
    });
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    expect(await screen.findByText("no such repository")).toBeTruthy();
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  });

  describe("behind an issue that is changed", () => {
    /** Three pages of one row each, and what was read of them. */
    function threePages() {
      resetTracker({ hasMore: { widget: true } });
      mock.request.mockImplementation(async (request: ClientRequest) => {
        const answer = await mock.defaultRequest(request);
        if (request.type !== "forge_list_issues" || answer.type !== "forge_issues") return answer;
        const summary = mock.issue(request.repo, `Row ${request.page}`).summary;
        return request.page === 1
          ? { ...answer, has_more: true }
          : {
              ...answer,
              issues: [{ ...summary, number: 100 + request.page }],
              has_more: request.page < 4,
            };
      });
    }
    const pagesRead = () =>
      requestsOfType("forge_list_issues").map((value) =>
        value.type === "forge_list_issues" ? value.page : null,
      );
    const more = () => fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    /** Saves another title, which reads the list again. */
    function rename(title: string) {
      const field = screen.getByLabelText("Issue title");
      fireEvent.change(field, { target: { value: title } });
      fireEvent.blur(field);
    }
    async function openWithPages() {
      threePages();
      await openIssue();
      more();
      await screen.findByText("Row 2");
      more();
      await screen.findByText("Row 3");
      expect(pagesRead()).toEqual([1, 2, 3]);
    }

    it("reads as many pages again, with the rows on screen until then", async () => {
      await openWithPages();
      let release = () => {};
      const promise = new Promise<void>((resolve) => {
        release = resolve;
      });
      mock.state.page1Gate = { repo: "widget", promise };
      rename("Another title");
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 1]));
      expect(screen.getByText("Row 3")).toBeTruthy();
      release();
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 1, 2, 3]));
      await act(async () => undefined);
      expect(screen.getAllByText("Row 3")).toHaveLength(1);
    });

    it("keeps a page that was on its way when the list was read again", async () => {
      await openWithPages();
      let release = () => {};
      mock.state.page2Gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      more();
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 4]));
      rename("Another title");
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 4, 1, 2]));
      release();
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 4, 1, 2, 3, 4]));
      expect(await screen.findAllByText("Row 4")).toHaveLength(1);
      await waitFor(() => expect(screen.queryByRole("button", { name: "Load more" })).toBeNull());
    });

    it("adds no page of the list before to a shorter one that replaced it", async () => {
      await openWithPages();
      let release = () => {};
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      let closed = false;
      const pages = mock.request.getMockImplementation();
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type !== "forge_list_issues" || !pages) return mock.defaultRequest(request);
        // The page is asked for while its issue is open, and answers after the refresh.
        const late = !closed && request.page === 4;
        const answer = await pages(request);
        if (late) await gate;
        return closed && !late && answer.type === "forge_issues"
          ? { ...answer, has_more: false }
          : answer;
      });
      more();
      await waitFor(() => expect(pagesRead()).toEqual([1, 2, 3, 4]));
      closed = true;
      rename("Another title");
      await waitFor(() => expect(screen.queryByText("Row 3")).toBeNull());
      expect(pagesRead()).toEqual([1, 2, 3, 4, 1]);
      release();
      await act(async () => {
        await gate;
      });
      await act(async () => undefined);
      expect(screen.queryByText("Row 4")).toBeNull();
      expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
    });

    it("reads no tracker again for a link", async () => {
      await openWithPages();
      fireEvent.click(screen.getByRole("button", { name: /Link to this thread/ }));
      expect(await screen.findByRole("button", { name: /Unlink/ })).toBeTruthy();
      expect(pagesRead()).toEqual([1, 2, 3]);
    });
  });

  it("drops a page that arrives after its project is hidden", async () => {
    resetTracker({
      projects: [
        {
          id: "proj_1",
          host: "host_local",
          path: "/work/widget",
          name: "widget",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
        {
          id: "proj_2",
          host: "host_local",
          path: "/work/other",
          name: "other",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
      ],
      repos: {
        "/work/widget": repo,
        "/work/other": { ...repo, repo: "other" },
      },
      hasMore: { widget: true, other: true },
    });
    let release = () => {};
    mock.state.page2Gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    render(<IssuesPage />);
    await screen.findAllByText("#12");
    const before = requestsOfType("forge_list_issues").filter(
      (value) => value.type === "forge_list_issues" && value.page === 1,
    ).length;
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));

    // Hold the relisting that follows hiding the project, so the delayed page
    // lands first.
    let releaseList = () => {};
    mock.state.page1Gate = {
      repo: "other",
      promise: new Promise<void>((resolve) => {
        releaseList = resolve;
      }),
    };
    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "widget" }));
    // It must not add the hidden project's rows back.
    await waitFor(() => {
      const now = requestsOfType("forge_list_issues").filter(
        (value) => value.type === "forge_list_issues" && value.page === 1,
      ).length;
      expect(now).toBeGreaterThan(before);
    });
    release();
    // The relisting is still held, so the hidden project's delayed page has
    // landed and there has been time to render it.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByText("Stale page row")).toBeNull();
    releaseList();
    await waitFor(() => expect(screen.queryByText("Reading trackers…")).toBeNull());
  });

  it("drops a page two that was in flight when the account changed", async () => {
    resetTracker({
      accounts: [account(), account({ account_id: "acct_2", username: "bob" })],
      hasMore: { widget: true },
    });
    let releasePage = () => {};
    mock.state.page2Gate = new Promise<void>((resolve) => {
      releasePage = resolve;
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));

    // Hold the new account's relisting, so the stale page would stay on
    // screen if it were spliced into the old group.
    let releaseList = () => {};
    mock.state.page1Gate = {
      repo: "widget",
      account: "acct_2",
      promise: new Promise<void>((resolve) => {
        releaseList = resolve;
      }),
    };
    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "bob" }));
    await waitFor(() =>
      expect(
        requestsOfType("forge_list_issues").some(
          (value) => value.type === "forge_list_issues" && value.account_id === "acct_2",
        ),
      ).toBe(true),
    );

    releasePage();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByText("Stale page row")).toBeNull();

    releaseList();
    await waitFor(() => expect(screen.queryByText("GitHub · alice")).toBeNull());
  });

  it("closes the issue that the account before had open", async () => {
    resetTracker({
      accounts: [account(), account({ account_id: "acct_2", username: "bob" })],
    });
    await openIssue();
    const box = await screen.findByLabelText<HTMLTextAreaElement>("New comment");
    fireEvent.change(box, { target: { value: "As alice" } });
    let releaseList = () => {};
    mock.state.page1Gate = {
      repo: "widget",
      account: "acct_2",
      promise: new Promise<void>((resolve) => {
        releaseList = resolve;
      }),
    };
    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "bob" }));
    // At once: a comment from it would go out as alice.
    expect(screen.queryByLabelText("New comment")).toBeNull();
    // Nor can it be opened as alice again until bob's rows are there.
    expect(screen.queryByText("#12")).toBeNull();
    releaseList();
    await screen.findByText("GitHub · bob");
    const row = screen.getByRole("button", { name: /Dark mode flickers/, hidden: true });
    expect(row.getAttribute("aria-current")).toBeNull();
    fireEvent.click(row);
    await waitFor(() =>
      expect(requestsOfType("forge_get_issue").at(-1)).toMatchObject({ account_id: "acct_2" }),
    );
    expect(row.getAttribute("aria-current")).toBe("true");
  });

  it("drops a page that arrives after the Linear team changed", async () => {
    const mapping = (team_id: string, team_key: string, team_name: string) => ({
      project_id: "proj_1",
      account_id: "lin_1",
      team_id,
      team_key,
      team_name,
    });
    resetTracker({
      mappings: [mapping("team_1", "ENG", "Engineering")],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    let releasePage = () => {};
    mock.state.page2Gate = new Promise<void>((resolve) => {
      releasePage = resolve;
    });
    const view = render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    expect(await screen.findByText("ENG-1")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));

    // The team was changed in Settings. The page learns of it on the next
    // connection, and the new team's first page is held so the
    // old team's page lands while the listing is still being replaced.
    let releaseList = () => {};
    mock.state.linearPageGate = new Promise<void>((resolve) => {
      releaseList = resolve;
    });
    mock.state.mappings = [mapping("team_2", "OPS", "Operations")];
    dropSession(view);
    reconnect(view);
    // Page one, the page still on its way, and the new team's page one.
    await waitFor(() => expect(requestsOfType("linear_list_issues")).toHaveLength(3));

    releasePage();
    await new Promise((resolve) => setTimeout(resolve, 50));
    // The old team's page belongs to a listing that no longer exists.
    expect(screen.queryByText("Stale Linear page row")).toBeNull();

    releaseList();
    expect(await screen.findByText("OPS-2")).toBeTruthy();
    expect(screen.queryByText("ENG-1")).toBeNull();
  });

  it("does not page a group that a new listing replaced", async () => {
    resetTracker({
      projects: [
        {
          id: "proj_1",
          host: "host_local",
          path: "/work/widget",
          name: "widget",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
        {
          id: "proj_2",
          host: "host_local",
          path: "/work/enterprise",
          name: "enterprise",
          created_at: "2026-01-01T00:00:00Z",
          git: true,
        },
      ],
      accounts: [
        account(),
        account({
          account_id: "acct_2",
          base_url: "https://github.example.test",
          username: "bob",
        }),
      ],
      repos: {
        "/work/widget": repo,
        "/work/enterprise": {
          ...repo,
          base_url: "https://github.example.test",
          repo: "enterprise",
        },
      },
      hasMore: { widget: true, enterprise: true },
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    await screen.findByText("GitHub · bob");
    const firstPages = requestsOfType("forge_list_issues").filter(
      (value) => value.type === "forge_list_issues" && value.page === 1,
    ).length;

    // Hold the relisting that hiding the project starts, so the superseded
    // group is still on screen when the test clicks it.
    let releaseList = () => {};
    mock.state.page1Gate = {
      repo: "enterprise",
      promise: new Promise<void>((resolve) => {
        releaseList = resolve;
      }),
    };
    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "widget" }));
    await waitFor(() => {
      const now = requestsOfType("forge_list_issues").filter(
        (value) => value.type === "forge_list_issues" && value.page === 1,
      ).length;
      expect(now).toBeGreaterThan(firstPages);
    });
    // An open menu marks the page behind it aria-hidden; close it so the
    // groups are part of the accessibility tree again.
    fireEvent.keyDown(document.body, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());

    const hiddenGroup = screen.getByRole("region", { name: "GitHub · alice" });
    const more = within(hiddenGroup).getByRole("button", { name: "Load more" });
    expect((more as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(more);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(
      requestsOfType("forge_list_issues").filter(
        (value) => value.type === "forge_list_issues" && value.page === 2,
      ),
    ).toHaveLength(0);

    releaseList();
    await waitFor(() => expect(screen.queryByText("Reading trackers…")).toBeNull());
  });

  it("pages a Linear discussion with comments_after and keeps both pages", async () => {
    resetTracker({
      mappings: [
        {
          project_id: "proj_1",
          account_id: "lin_1",
          team_id: "team_1",
          team_key: "ENG",
          team_name: "Engineering",
        },
      ],
      linearAccounts: [
        { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
      ],
    });
    render(<IssuesPage />);
    expect(await screen.findByText("Linear · Acme")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: /Rate limit the import/ }));
    expect(await screen.findByText("First page comment.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Load more comments" }));
    expect(await screen.findByText("Second page comment.")).toBeTruthy();
    expect(screen.getByText("First page comment.")).toBeTruthy();
    expect(
      requestsOfType("linear_get_issue").some(
        (value) => value.type === "linear_get_issue" && value.comments_after === "lc_2",
      ),
    ).toBe(true);
  });
});

describe("a connection that drops", () => {
  /** The list with its second page loaded. */
  async function twoPages() {
    resetTracker({ hasMore: { widget: true } });
    const view = render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    await screen.findByText("Stale page row");
    return view;
  }

  /** Holds the first page of the next listing until released. */
  function holdListing() {
    let release = () => {};
    mock.state.page1Gate = {
      repo: "widget",
      promise: new Promise<void>((resolve) => {
        release = resolve;
      }),
    };
    return () => release();
  }

  const pagesRead = () =>
    requestsOfType("forge_list_issues").map((value) =>
      value.type === "forge_list_issues" ? value.page : null,
    );

  it("keeps every row and reads nothing when the session is resumed", async () => {
    const view = await twoPages();
    const before = mock.request.mock.calls.length;
    const row = screen.getByText("Stale page row");

    setStatus(view, "degraded");
    expect(screen.getByText("Stale page row")).toBe(row);
    expect(screen.queryByText("Reading trackers…")).toBeNull();
    setStatus(view, "ready");
    await act(async () => undefined);

    expect(screen.getByText("Stale page row")).toBe(row);
    expect(mock.request.mock.calls).toHaveLength(before);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("marks the rows until a full reconnect has read as many pages again, once", async () => {
    const view = await twoPages();
    const row = screen.getByText("Stale page row");
    const accountsRead = requestsOfType("forge_list_accounts").length;
    const release = holdListing();

    dropSession(view);
    expect(screen.getByRole("status").textContent).toBe("Reconnecting");
    // The handshake reads the projects again: the same ones, in a new list.
    mock.state.projects = [...mock.state.projects];
    reconnect(view);
    await waitFor(() => expect(pagesRead()).toEqual([1, 2, 1]));
    expect(screen.getByRole("status").textContent).toBe("Refreshing…");
    expect(screen.getByText("Stale page row")).toBe(row);
    expect(screen.queryByText("Reading trackers…")).toBeNull();

    release();
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    expect(screen.getByText("Stale page row")).toBe(row);
    expect(pagesRead()).toEqual([1, 2, 1, 2]);
    expect(requestsOfType("forge_list_accounts")).toHaveLength(accountsRead + 1);
  });

  it("replaces rows the tracker no longer lists after a full reconnect", async () => {
    const view = render(<IssuesPage />);
    await screen.findByText("#12");
    mock.state.hideRow = true;
    dropSession(view);
    expect(screen.getByText("#12")).toBeTruthy();
    reconnect(view);
    await waitFor(() => expect(screen.queryByText("#12")).toBeNull());
  });

  it("keeps the rows when the connection drops again before they are read", async () => {
    const view = await twoPages();
    dropSession(view);
    let cut = () => {};
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_list_issues") return mock.defaultRequest(request);
      await new Promise<void>((resolve) => {
        cut = resolve;
      });
      throw new Error("the connection closed");
    });
    reconnect(view);
    await waitFor(() => expect(pagesRead()).toEqual([1, 2, 1]));
    dropSession(view);
    await act(async () => cut());
    expect(screen.getByText("Stale page row")).toBeTruthy();
    expect(screen.queryByText("the connection closed")).toBeNull();

    mock.request.mockImplementation(mock.defaultRequest);
    reconnect(view);
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    expect(screen.getByText("Stale page row")).toBeTruthy();
    expect(pagesRead()).toEqual([1, 2, 1, 1, 2]);
  });

  it("reads again after the connection cut a page off, with no error", async () => {
    resetTracker({ hasMore: { widget: true } });
    const view = render(<IssuesPage />);
    await screen.findByText("#12");
    let cut = () => {};
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_list_issues") return mock.defaultRequest(request);
      await new Promise<void>((resolve) => {
        cut = resolve;
      });
      throw new Error("the page timed out");
    });
    fireEvent.click(screen.getByRole("button", { name: "Load more" }));
    await waitFor(() => expect(pagesRead()).toEqual([1, 2]));
    // The path is down, and the daemon session is kept.
    setStatus(view, "degraded");
    await act(async () => cut());
    expect(screen.queryByText("the page timed out")).toBeNull();
    expect(screen.getByText("#12")).toBeTruthy();

    mock.request.mockImplementation(mock.defaultRequest);
    setStatus(view, "ready");
    await waitFor(() => expect(pagesRead()).toEqual([1, 2, 1]));
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    expect(screen.getByText("#12")).toBeTruthy();
  });

  it("reads the thread's issue links again after a full reconnect", async () => {
    const view = render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await waitFor(() => expect(requestsOfType("list_thread_issues")).toHaveLength(1));
    expect(screen.queryByRole("button", { name: /Unlink/ })).toBeNull();
    // Another device linked the issue while this one was away.
    mock.state.linked = true;
    dropSession(view);
    reconnect(view);
    expect(await screen.findByRole("button", { name: /Unlink/ })).toBeTruthy();
    expect(requestsOfType("list_thread_issues")).toHaveLength(2);
  });

  it("reads an open issue again when the connection cut its read off", async () => {
    const view = render(<IssuesPage />);
    const row = await screen.findByRole("button", { name: /Dark mode flickers/ });
    let cut = () => {};
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_get_issue") return mock.defaultRequest(request);
      await new Promise<void>((resolve) => {
        cut = resolve;
      });
      throw new Error("the connection closed");
    });
    fireEvent.click(row);
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(1));
    dropSession(view);
    await act(async () => cut());
    expect(await screen.findByText("the connection closed")).toBeTruthy();

    mock.request.mockImplementation(mock.defaultRequest);
    reconnect(view);
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(2));
    await waitFor(() => expect(screen.queryByText("the connection closed")).toBeNull());
  });

  it("shows none of another computer's rows", async () => {
    const view = await twoPages();
    holdListing();
    mock.state.focus = "machine_2";
    view.rerender(<IssuesPage />);
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByText("Stale page row")).toBeNull();
  });

  it("shows no rows of a different daemon that answers at the same address", async () => {
    const view = await twoPages();
    holdListing();
    dropSession(view);
    mock.state.localHostId = "host_other";
    reconnect(view);
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByText("Stale page row")).toBeNull();
  });
});

describe("another computer of the same name", () => {
  let answering: string;
  beforeEach(() => {
    answering = "journal:first";
    setKeptHosts({
      ofThread: () => null,
      ofComputer: () => null,
      ofClient: () => answering,
      front: () => "",
      countOf: () => 0,
      mayTake: () => false,
      hasThread: () => false,
      remember: () => undefined,
    } satisfies KeptHosts);
  });
  afterEach(resetKeptHostsForTests);

  const box = () => screen.getByRole<HTMLInputElement>("textbox", { name: "Search issues" });

  it("is not asked for what was searched on the first", async () => {
    const view = render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.change(box(), { target: { value: "unreleased" } });
    fireEvent.submit(box().closest("form") as HTMLFormElement);
    await waitFor(() =>
      expect(requestsOfType("forge_list_issues").at(-1)).toMatchObject({ query: "unreleased" }),
    );
    await screen.findByText("#12");

    dropSession(view);
    mock.request.mockClear();
    answering = "journal:second";
    reconnect(view);
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(1));
    expect(requestsOfType("forge_list_issues")[0]).toMatchObject({ query: null });
    expect(box().value).toBe("");
  });

  it("keeps the search for the same one that is back", async () => {
    const view = render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.change(box(), { target: { value: "unreleased" } });
    dropSession(view);
    reconnect(view);
    await act(async () => undefined);
    expect(box().value).toBe("unreleased");
  });
});

describe("a listing that is refused after the page was left", () => {
  it("is not what the next visit starts with", async () => {
    render(<IssuesPage />);
    await screen.findByText("#12");
    cleanup();

    let refuse = () => {};
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_list_issues") return mock.defaultRequest(request);
      await refused;
      throw new ReinRequestError(protoError("forbidden", "No access."));
    });
    mock.request.mockClear();
    render(<IssuesPage />);
    expect(screen.getByText("#12")).toBeTruthy();
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(1));
    cleanup();
    await act(async () => refuse());

    mock.request.mockImplementation((request: ClientRequest) =>
      request.type === "forge_list_issues"
        ? new Promise<ResponseBody>(() => undefined)
        : mock.defaultRequest(request),
    );
    render(<IssuesPage />);
    await act(async () => undefined);
    expect(screen.queryByText("#12")).toBeNull();
  });
});

describe("a client that is replaced", () => {
  const body = () => screen.getByLabelText<HTMLTextAreaElement>("Issue description");
  const updates = () => requestsOfType("forge_update_issue");

  /** A sign-in or a pairing: another client, and the host its handshake names. */
  function replaceClient(view: View, host = "host_local") {
    mock.state.localHostId = host;
    act(() => {
      mock.inUse.client = { ...mock.client };
      for (const listener of [...mock.changed]) listener();
    });
    view.rerender(<IssuesPage />);
  }

  async function choose() {
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await screen.findByLabelText("Issue title");
  }

  async function typeEverywhere() {
    const view = render(<IssuesPage />);
    await choose();
    fireEvent.change(screen.getByLabelText("Issue title"), { target: { value: "It flickers" } });
    fireEvent.change(body(), { target: { value: "A longer story" } });
    fireEvent.change(screen.getByLabelText("Labels"), { target: { value: "bug, ui" } });
    fireEvent.change(screen.getByLabelText("Assignees"), { target: { value: "carol" } });
    return view;
  }

  it("brings unsaved edits back to the same issue, and sends them only on Save", async () => {
    const view = await typeEverywhere();
    replaceClient(view);
    expect(screen.queryByLabelText("Issue title")).toBeNull();
    await choose();
    const title = screen.getByLabelText<HTMLInputElement>("Issue title");
    const labels = screen.getByLabelText<HTMLInputElement>("Labels");
    const assignees = screen.getByLabelText<HTMLInputElement>("Assignees");
    expect(title.value).toBe("It flickers");
    expect(body().value).toBe("A longer story");
    expect(labels.value).toBe("bug, ui");
    expect(assignees.value).toBe("carol");
    // Passing through the fields is not a decision to save them.
    for (const field of [title, body(), labels, assignees]) fireEvent.blur(field);
    await act(async () => undefined);
    expect(updates()).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByText("Unsaved changes")).toBeNull());
    expect(updates()).toMatchObject([
      {
        account_id: "acct_1",
        update: {
          title: "It flickers",
          body: "A longer story",
          labels: ["bug", "ui"],
          assignees: ["carol"],
          state: null,
        },
      },
    ]);
  });

  it("shows none of them on another computer, and has them back on the first", async () => {
    const view = await typeEverywhere();
    replaceClient(view, "host_other");
    await choose();
    expect(body().value).toBe("The list flashes.");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
    replaceClient(view);
    await choose();
    expect(body().value).toBe("A longer story");
  });

  it("shows none of them with another account", async () => {
    const view = await typeEverywhere();
    mock.state.accounts = [account({ account_id: "acct_2" })];
    replaceClient(view);
    await choose();
    expect(body().value).toBe("The list flashes.");
  });

  it("opens no issue under the last computer's host before the handshake", async () => {
    const view = await typeEverywhere();
    mock.state.handshaken = false;
    replaceClient(view);
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await act(async () => undefined);
    expect(screen.queryByLabelText("Issue title")).toBeNull();
    mock.state.handshaken = true;
    view.rerender(<IssuesPage />);
    await screen.findByLabelText("Issue title");
    expect(body().value).toBe("A longer story");
  });

  it("drops them on Reset", async () => {
    const view = await typeEverywhere();
    replaceClient(view);
    await choose();
    fireEvent.click(screen.getByRole("button", { name: "Reset" }));
    expect(body().value).toBe("The list flashes.");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
    expect(updates()).toHaveLength(0);
  });

  it("keeps an edit whose save failed with the old client", async () => {
    let refuse = () => {};
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== "forge_update_issue") return mock.defaultRequest(request);
      await new Promise<void>((resolve) => {
        refuse = resolve;
      });
      throw new Error("the client stopped");
    });
    const view = render(<IssuesPage />);
    await choose();
    fireEvent.change(body(), { target: { value: "A longer story" } });
    fireEvent.blur(body());
    await waitFor(() => expect(updates()).toHaveLength(1));
    replaceClient(view);
    await act(async () => refuse());
    await choose();
    expect(body().value).toBe("A longer story");
    expect(screen.getByText("Unsaved changes")).toBeTruthy();
    expect(updates()).toHaveLength(1);
  });

  it("reads the issue again when the old client's save lands after its read", async () => {
    let land = () => {};
    let stored = "The list flashes.";
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_update_issue") {
        await new Promise<void>((resolve) => {
          land = resolve;
        });
        stored = request.update.body ?? stored;
      }
      const response = await mock.defaultRequest(request);
      return response.type === "forge_issue"
        ? { ...response, issue: { ...response.issue, body: stored } }
        : response;
    });
    const view = render(<IssuesPage />);
    await choose();
    fireEvent.change(body(), { target: { value: "A longer story" } });
    fireEvent.blur(body());
    await waitFor(() => expect(updates()).toHaveLength(1));
    replaceClient(view);
    await choose();
    expect(screen.getByText("Unsaved changes")).toBeTruthy();
    await act(async () => land());
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(3));
    await screen.findByLabelText("Issue description");
    expect(body().value).toBe("A longer story");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
    expect(updates()).toHaveLength(1);
  });
});

describe("Linear capabilities", () => {
  it("comes from the daemon's linear field, not the UI's own defaults", () => {
    const caps = issueCapabilitiesFor(
      "linear",
      undefined,
      [capabilityEntry("github", issueCapabilities())],
      linearCapabilities({ linked_pull_requests: false }),
    );
    expect(caps.read).toBe(true);
    expect(caps.comments).toBe(true);
    expect(caps.linked_pull_requests).toBe(false);
  });

  it("offers nothing for Linear when the daemon sends no linear field", () => {
    expect(issueCapabilitiesFor("linear", undefined, [], null).read).toBe(false);
  });
});

describe("Linear state families", () => {
  it("shows a duplicate as closed", () => {
    const row = linearIssueRow("lin_1", {
      id: "iss_dup",
      identifier: "ENG-9",
      title: "Replaced by ENG-1",
      state_name: "Duplicate",
      state_type: "duplicate",
      team_id: "team_1",
      team_key: "ENG",
      assignees: [],
      labels: [],
      updated_at: "2026-01-02T00:00:00Z",
      url: "https://linear.app/acme/issue/ENG-9",
    });
    expect(row.state).toBe("closed");
  });
});

describe("the phone layout", () => {
  it("keeps the issue filters on one row that scrolls sideways", () => {
    const source = readFileSync("src/features/issues/IssuesPage.tsx", "utf8");
    // Five involvement filters do not fit across a 360 px screen. Wrapped, the
    // second row drew under Projects; one scrolling row, like the pull
    // request filters, never overlaps.
    expect(source).toMatch(/phone:overflow-x-auto/);
    expect(source).not.toMatch(/flex-wrap/);
  });
});

describe("the Issues page in another language", () => {
  afterEach(async () => {
    await setLocalePreference("en");
  });

  it("words the page and the issue pane in Japanese, and keeps tracker text as sent", async () => {
    resetTracker({
      detailLabels: [
        { name: "bug", color: null },
        { name: "frontend", color: null },
      ],
      detailAssignees: [
        { login: "alice", name: null },
        { login: "bob", name: null },
      ],
    });
    await setLocalePreference("ja");
    render(<IssuesPage />);
    expect(await screen.findByRole("heading", { name: "Issue", level: 1 })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "クローズ" })).toBeTruthy();
    expect(screen.getByPlaceholderText("トラッカーを検索")).toBeTruthy();

    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    const title = await screen.findByLabelText("Issue のタイトル");
    // The issue's own title is the tracker's, never translated.
    expect((title as HTMLInputElement).value).toBe("Dark mode flickers");
    expect(screen.getByText("オープン", { selector: ".q-issue-state" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Issue をクローズ" })).toBeTruthy();
    // The read-only list of assignees joins the Japanese way; the editable
    // field keeps the comma-separated text it is saved from.
    expect(screen.getByText("alice、bob")).toBeTruthy();
    expect((screen.getByDisplayValue("alice, bob") as HTMLInputElement).value).toBe("alice, bob");
    expect(screen.getByDisplayValue("bug, frontend")).toBeTruthy();
  });

  async function openJapaneseIssueWithLabels() {
    resetTracker({
      detailLabels: [
        { name: "bug", color: null },
        { name: "frontend", color: null },
      ],
      detailAssignees: [
        { login: "alice", name: null },
        { login: "bob", name: null },
      ],
    });
    await setLocalePreference("ja");
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    // The fetched detail has arrived once its assignees are listed.
    await screen.findByText("alice、bob");
  }

  it("sends nothing when Labels and Assignees lose focus unedited in Japanese", async () => {
    await openJapaneseIssueWithLabels();
    // The fields hold the comma-separated text they are saved from, so an
    // untouched field round-trips to the same list and asks for no update.
    fireEvent.blur(screen.getByLabelText("ラベル"));
    fireEvent.blur(screen.getByLabelText("担当者"));
    // A title edit after the blurs proves the page had time to send anything.
    const title = screen.getByLabelText("Issue のタイトル");
    fireEvent.change(title, { target: { value: "Dark mode flickers on load" } });
    fireEvent.blur(title);
    await waitFor(() => expect(requestsOfType("forge_update_issue")).toHaveLength(1));
    expect(requestsOfType("forge_update_issue")[0]).toMatchObject({
      update: { title: "Dark mode flickers on load" },
    });
  });

  it("saves edited Labels and Assignees as plain lists in Japanese", async () => {
    await openJapaneseIssueWithLabels();
    const labels = screen.getByLabelText("ラベル");
    fireEvent.change(labels, { target: { value: "bug, frontend, ui" } });
    fireEvent.blur(labels);
    await waitFor(() => expect(requestsOfType("forge_update_issue")).toHaveLength(1));
    expect(requestsOfType("forge_update_issue")[0]).toMatchObject({
      update: { labels: ["bug", "frontend", "ui"] },
    });
    const assignees = screen.getByLabelText("担当者");
    fireEvent.change(assignees, { target: { value: "alice, bob, carol" } });
    fireEvent.blur(assignees);
    await waitFor(() => expect(requestsOfType("forge_update_issue")).toHaveLength(2));
    expect(requestsOfType("forge_update_issue")[1]).toMatchObject({
      update: { assignees: ["alice", "bob", "carol"] },
    });
  });

  it("names an unmatched project in Spanish with its name in bold", async () => {
    resetTracker({
      accounts: [
        account({
          account_id: "acct_gl",
          forge: "gitlab",
          base_url: "https://gitlab.com",
          username: "alice",
        }),
      ],
    });
    await setLocalePreference("es");
    render(<IssuesPage />);
    const note = await screen.findByText(/ninguna cuenta de GitHub coincide con este repositorio/);
    expect(note.querySelector("strong")?.textContent).toBe("widget");
  });
});

const ENG_TEAM = {
  mappings: [
    {
      project_id: "proj_1",
      account_id: "lin_1",
      team_id: "team_1",
      team_key: "ENG",
      team_name: "Engineering",
    },
  ],
  linearAccounts: [
    { account_id: "lin_1", name: "Acme", email: null, created_at: "2026-01-01T00:00:00Z" },
  ],
};

describe("filing an issue", () => {
  async function openDialog() {
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(await screen.findByRole("button", { name: "New issue" }));
    return screen.findByRole("dialog", { name: "New issue" });
  }

  it("sends the project's account and opens what the tracker stored", async () => {
    const dialog = await openDialog();
    const submit = within(dialog).getByRole<HTMLButtonElement>("button", { name: "Create issue" });
    expect(submit.disabled).toBe(true);
    fireEvent.change(within(dialog).getByLabelText("Title"), {
      target: { value: " Rows overlap " },
    });
    fireEvent.change(within(dialog).getByLabelText("Description"), {
      target: { value: "On a phone." },
    });
    fireEvent.change(within(dialog).getByLabelText("Labels"), { target: { value: "bug, ui," } });
    fireEvent.click(submit);
    await waitFor(() => expect(requestsOfType("forge_create_issue")).toHaveLength(1));
    expect(requestsOfType("forge_create_issue")[0]).toEqual({
      type: "forge_create_issue",
      account_id: "acct_1",
      repo,
      issue: {
        title: "Rows overlap",
        body: "On a phone.",
        labels: ["bug", "ui"],
        assignees: [],
      },
    });
    await waitFor(() =>
      expect(requestsOfType("forge_get_issue").at(-1)).toMatchObject({ number: 31 }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("names what the tracker left out", async () => {
    mock.state.storedLabels = ["bug"];
    vi.mocked(pushToast).mockClear();
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
    fireEvent.change(within(dialog).getByLabelText("Labels"), { target: { value: "bug, ui" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ description: "ui" })),
    );
  });

  it("keeps the draft when the tracker refuses it", async () => {
    mock.state.fail = "forge_create_issue";
    const dialog = await openDialog();
    const title = within(dialog).getByLabelText<HTMLInputElement>("Title");
    fireEvent.change(title, { target: { value: "Overlap" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
    expect((await within(dialog).findByRole("alert")).textContent).toContain("briefly unavailable");
    expect(title.value).toBe("Overlap");
  });

  describe("whose answer never came", () => {
    const title = (dialog: HTMLElement) =>
      within(dialog).getByLabelText<HTMLInputElement>("Title").value;

    it("keeps the warning when an older daemon reports a conflict after filing", async () => {
      const dialog = await openDialog();
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "forge_create_issue") {
          throw new ReinRequestError(protoError("conflict", "Read back failed"));
        }
        return mock.defaultRequest(request);
      });
      fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
      fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
      expect((await within(dialog).findByRole("alert")).textContent).toContain(
        "may already be filed",
      );
      expect(formDrafts.read(NEW_ISSUE)).toHaveProperty("asked");
      expect(requestsOfType("forge_create_issue")).toHaveLength(1);
    });

    it("may be filed already: it says so, also after the page was left, and reads the list", async () => {
      loseAnswerTo("forge_create_issue");
      let dialog = await openDialog();
      const lists = requestsOfType("forge_list_issues").length;
      fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
      fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
      expect((await within(dialog).findByRole("alert")).textContent).toContain(
        "may already be filed",
      );
      await waitFor(() =>
        expect(requestsOfType("forge_list_issues").length).toBeGreaterThan(lists),
      );
      cleanup();

      mock.request.mockImplementation(mock.defaultRequest);
      dialog = await openDialog();
      expect(title(dialog)).toBe("Overlap");
      expect(within(dialog).getByRole("alert").textContent).toContain("may already be filed");
      // Emptied, it is another issue.
      fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "" } });
      expect(within(dialog).queryByRole("alert")).toBeNull();
    });

    it("is not said of one that never left, nor of one the tracker refused", async () => {
      resetTracker({ ...ENG_TEAM, repos: {} });
      const dialog = await openLinear();
      await waitFor(() => expect(create(dialog).disabled).toBe(false));
      loseAnswerTo("linear_project_teams");
      fireEvent.click(create(dialog));
      const alert = await within(dialog).findByRole("alert");
      expect(alert.textContent).not.toContain("may already be filed");
      expect(requestsOfType("linear_create_issue")).toHaveLength(0);

      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "linear_create_issue") {
          throw new ReinRequestError(protoError("forbidden", "Not your team."));
        }
        return mock.defaultRequest(request);
      });
      fireEvent.click(create(dialog));
      await waitFor(() =>
        expect(within(dialog).getByRole("alert").textContent).toBe("Not your team."),
      );
      const kept = formDrafts.read(NEW_ISSUE);
      expect(kept).toMatchObject({ title: "Overlap" });
      expect(kept).not.toHaveProperty("asked");
    });

    it("takes along nothing that was typed since, on another visit", async () => {
      resetTracker({ ...ENG_TEAM, repos: {} });
      let dialog = await openLinear();
      await waitFor(() => expect(create(dialog).disabled).toBe(false));
      let answer = () => {};
      const answered = new Promise<void>((resolve) => {
        answer = resolve;
      });
      let isFirst = true;
      mock.request.mockImplementation(async (request: ClientRequest) => {
        // Only the look that the press began takes its time.
        if (request.type === "linear_project_teams" && isFirst) {
          isFirst = false;
          await answered;
        }
        return mock.defaultRequest(request);
      });
      fireEvent.click(create(dialog));
      cleanup();
      dialog = await openLinear();
      fireEvent.change(within(dialog).getByLabelText("Title"), {
        target: { value: "Overlap, and more" },
      });
      await act(async () => answer());
      await waitFor(() => expect(requestsOfType("linear_create_issue")).toHaveLength(1));
      expect(requestsOfType("linear_create_issue")[0]).toMatchObject({
        issue: { title: "Overlap" },
      });
      // The mark of that send is gone with its answer, and the newer words are not.
      await waitFor(() => expect(formDrafts.read(NEW_ISSUE)).not.toHaveProperty("asked"));
      expect(formDrafts.read(NEW_ISSUE)).toMatchObject({ title: "Overlap, and more" });
    });
  });

  it("goes nowhere else by itself when the place it was written for is not here", async () => {
    let dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Secret" } });
    cleanup();
    resetIssuesMemory();

    // The project was hidden or removed meanwhile, and only another one is left.
    const gadget = { ...repo, repo: "gadget" };
    resetTracker({ repos: { "/work/widget": gadget } });
    dialog = await openDialog();
    expect((await within(dialog).findByRole("alert")).textContent).toContain(
      "You wrote this for acme/widget",
    );
    expect(create(dialog).disabled).toBe(true);
    fireEvent.keyDown(within(dialog).getByLabelText("Title"), { key: "Enter" });
    expect(requestsOfType("forge_create_issue")).toHaveLength(0);

    fireEvent.click(within(dialog).getByRole("button", { name: "Use acme/gadget" }));
    await waitFor(() => expect(create(dialog).disabled).toBe(false));
    expect(within(dialog).queryByRole("alert")).toBeNull();
    fireEvent.click(create(dialog));
    await waitFor(() => expect(requestsOfType("forge_create_issue")).toHaveLength(1));
    expect(requestsOfType("forge_create_issue")[0]).toMatchObject({
      repo: gadget,
      issue: { title: "Secret" },
    });
  });

  it("keeps what was typed when the page is left, and nothing once it was filed", async () => {
    let dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
    fireEvent.change(within(dialog).getByLabelText("Description"), {
      target: { value: "On a phone." },
    });
    cleanup();
    dialog = await openDialog();
    expect(within(dialog).getByLabelText<HTMLInputElement>("Title").value).toBe("Overlap");
    expect(within(dialog).getByLabelText<HTMLTextAreaElement>("Description").value).toBe(
      "On a phone.",
    );
    fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(formDrafts.read(NEW_ISSUE)).toBeNull();
  });

  it("files in a Linear team when the project has no forge repository", async () => {
    resetTracker({ ...ENG_TEAM, repos: {} });
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: "New issue" }));
    const dialog = await screen.findByRole("dialog", { name: "New issue" });
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
    await waitFor(() =>
      expect(requestsOfType("linear_create_issue")[0]).toMatchObject({
        project_id: "proj_1",
        issue: { title: "Overlap" },
      }),
    );
    expect(requestsOfType("forge_create_issue")).toHaveLength(0);
  });

  /** The project's Linear team, as it is mapped by now. */
  const team = (id: string, name: string) => [
    { ...ENG_TEAM.mappings[0], team_id: id, team_key: name.slice(0, 3), team_name: name },
  ];
  const openLinear = async () => {
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: "New issue" }));
    const dialog = await screen.findByRole("dialog", { name: "New issue" });
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
    return dialog;
  };
  const create = (dialog: HTMLElement) =>
    within(dialog).getByRole<HTMLButtonElement>("button", { name: "Create issue" });

  it("sends nothing to a team an earlier visit left, and asks about the one there is now", async () => {
    resetTracker({ ...ENG_TEAM, repos: {} });
    await openLinear();
    cleanup();

    mock.state.mappings = team("team_2", "Design");
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "linear_project_teams") await answered;
      return mock.defaultRequest(request);
    });
    const dialog = await openLinear();
    expect(create(dialog).disabled).toBe(true);
    // Enter in the title goes the same way as the button.
    fireEvent.keyDown(within(dialog).getByLabelText("Title"), { key: "Enter" });
    await act(async () => answer());
    expect((await within(dialog).findByRole("alert")).textContent).toContain("has changed");
    expect(create(dialog).disabled).toBe(true);
    expect(requestsOfType("linear_create_issue")).toHaveLength(0);

    fireEvent.click(within(dialog).getByRole("button", { name: /^Use / }));
    await waitFor(() => expect(create(dialog).disabled).toBe(false));
    fireEvent.click(create(dialog));
    await waitFor(() => expect(requestsOfType("linear_create_issue")).toHaveLength(1));
  });

  it("files with the computer that checked the team, whichever is in front by then", async () => {
    resetTracker({ ...ENG_TEAM, repos: {} });
    const dialog = await openLinear();
    await waitFor(() => expect(create(dialog).disabled).toBe(false));
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "linear_project_teams") await answered;
      return mock.defaultRequest(request);
    });
    fireEvent.click(create(dialog));
    const other = vi.fn(mock.defaultRequest);
    act(() => {
      mock.inUse.client = { ...mock.client, request: other };
      for (const listener of [...mock.changed]) listener();
    });
    await act(async () => answer());
    await waitFor(() => expect(requestsOfType("linear_create_issue")).toHaveLength(1));
    expect(other.mock.calls.some(([request]) => request.type === "linear_create_issue")).toBe(
      false,
    );
  });

  it("asks again when the team changed while the dialog was open", async () => {
    resetTracker({ ...ENG_TEAM, repos: {} });
    const dialog = await openLinear();
    await waitFor(() => expect(create(dialog).disabled).toBe(false));
    mock.state.mappings = team("team_2", "Design");
    fireEvent.click(create(dialog));
    expect((await within(dialog).findByRole("alert")).textContent).toContain("nothing was sent");
    expect(requestsOfType("linear_create_issue")).toHaveLength(0);
    expect(within(dialog).getByLabelText<HTMLInputElement>("Title").value).toBe("Overlap");
  });

  describe("where it was said to go (ADR-324)", () => {
    const COMPARES = linearCapabilities({ expected_destination: true });
    const compares = (says: boolean) => {
      mock.inUse.client = { ...mock.client, issueCreateExpectations: says } as typeof mock.client;
    };

    it("goes along to a daemon that compares it", async () => {
      resetTracker({ ...ENG_TEAM, repos: {}, linearCapabilities: COMPARES });
      compares(true);
      const dialog = await openLinear();
      await waitFor(() => expect(create(dialog).disabled).toBe(false));
      fireEvent.click(create(dialog));
      await waitFor(() => expect(requestsOfType("linear_create_issue")).toHaveLength(1));
      expect(requestsOfType("linear_create_issue")[0]).toMatchObject({
        expected: { account_id: "lin_1", team_id: "team_1" },
      });
    });

    it.each([
      ["daemon", false, COMPARES],
      ["tracker", true, linearCapabilities()],
    ])("is left out where the %s does not", async (_, says, capabilities) => {
      resetTracker({ ...ENG_TEAM, repos: {}, linearCapabilities: capabilities });
      compares(says);
      const dialog = await openLinear();
      await waitFor(() => expect(create(dialog).disabled).toBe(false));
      fireEvent.click(create(dialog));
      await waitFor(() => expect(requestsOfType("linear_create_issue")).toHaveLength(1));
      expect(requestsOfType("linear_create_issue")[0]).not.toHaveProperty("expected");
    });

    it("keeps the draft and names the new team when it changed as the issue was sent", async () => {
      resetTracker({ ...ENG_TEAM, repos: {}, linearCapabilities: COMPARES });
      compares(true);
      const dialog = await openLinear();
      await waitFor(() => expect(create(dialog).disabled).toBe(false));
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (request.type === "linear_create_issue") {
          mock.state.mappings = team("team_2", "Design");
          throw new ReinRequestError(protoError("conflict", "The team changed."));
        }
        return mock.defaultRequest(request);
      });
      fireEvent.click(create(dialog));
      expect((await within(dialog).findByRole("alert")).textContent).toContain("nothing was sent");
      expect(within(dialog).getByRole("button", { name: /^Use / })).toBeTruthy();
      expect(within(dialog).getByLabelText<HTMLInputElement>("Title").value).toBe("Overlap");
      expect(requestsOfType("linear_create_issue")).toHaveLength(1);
    });
  });

  it("is not offered by a daemon or tracker that cannot file one", async () => {
    // An older daemon sends no `create` field at all.
    const older = issueCapabilities();
    delete (older as Partial<ForgeIssueCapabilities>).create;
    resetTracker({ capabilities: [capabilityEntry("github", older)] });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    expect(screen.queryByRole("button", { name: "New issue" })).toBeNull();
  });
});

describe("a project that is mapped anew on another device", () => {
  const jiraAccount = (id: string, site: string) => ({
    account_id: id,
    site,
    email: `${id}@example.test`,
    name: id,
    created_at: "2026-01-01T00:00:00Z",
  });
  /** What the computer has mapped by now, and whether it says where it read. */
  let bound: { account: string; site: string; project: string };
  let says: boolean;

  beforeEach(() => {
    resetTracker({ repos: {} });
    mock.state.jira = true;
    bound = { account: "jira_1", site: "https://acme.atlassian.net", project: "10000" };
    says = true;
    mock.request.mockImplementation(async (request: ClientRequest) => {
      const answer = await mock.defaultRequest(request);
      switch (answer.type) {
        case "jira_accounts":
          return {
            ...answer,
            accounts: [
              jiraAccount("jira_1", "https://acme.atlassian.net"),
              jiraAccount("jira_2", "https://other.atlassian.net"),
            ],
          };
        case "jira_project_bindings":
          return {
            ...answer,
            bindings: answer.bindings.map((binding) => ({
              ...binding,
              account_id: bound.account,
              project: { ...binding.project, id: bound.project },
            })),
          };
        case "jira_issues":
          return {
            ...answer,
            issues: answer.issues.map((row) => ({
              ...row,
              title: `${row.title} of ${bound.account}`,
              site: bound.site,
              jira_project_id: bound.project,
            })),
            ...(says
              ? { from: { account_id: bound.account, jira_project_id: bound.project } }
              : {}),
          };
        default:
          return answer;
      }
    });
  });

  const remap = () => {
    bound = { account: "jira_2", site: "https://other.atlassian.net", project: "20000" };
  };
  const search = (term: string) => {
    const input = screen.getByRole("textbox", { name: "Search issues" });
    fireEvent.change(input, { target: { value: term } });
    fireEvent.submit(input.closest("form") as HTMLFormElement);
  };

  it("lists the new one under its own account, and opens nothing of the old one's", async () => {
    render(<IssuesPage />);
    await screen.findByText("Printer is on fire of jira_1");
    remap();
    search("printer");
    const row = await screen.findByRole("button", { name: /Printer is on fire of jira_2/ });
    expect(screen.getByText("Jira · other.atlassian.net")).toBeTruthy();
    fireEvent.click(row);
    await waitFor(() =>
      expect(requestsOfType("jira_get_issue")[0]).toMatchObject({ account_id: "jira_2" }),
    );
  });

  it("adds no page of the new one to the old one's rows", async () => {
    render(<IssuesPage />);
    await screen.findByText("Printer is on fire of jira_1");
    remap();
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    await screen.findByText("Printer is on fire of jira_2");
    expect(screen.queryByText(/of jira_1/)).toBeNull();
    expect(screen.queryByText("Jira · acme.atlassian.net")).toBeNull();
  });

  it("says so, and does not ask on and on, when the mapping read again is the same", async () => {
    render(<IssuesPage />);
    await screen.findByText("Printer is on fire of jira_1");
    const answer = mock.request.getMockImplementation() ?? mock.defaultRequest;
    mock.request.mockImplementation(async (request: ClientRequest) => {
      const body = await answer(request);
      return body.type === "jira_issues"
        ? { ...body, from: { account_id: "jira_9", jira_project_id: "90000" } }
        : body;
    });
    const lists = requestsOfType("jira_list_issues").length;
    search("printer");
    expect(await screen.findByText(/come from somewhere else now/)).toBeTruthy();
    expect(screen.queryByText(/Printer is on fire/)).toBeNull();
    await act(async () => undefined);
    expect(requestsOfType("jira_list_issues")).toHaveLength(lists + 1);
  });

  /** The computer refuses to go on from `cursor` for as long as `when` says. */
  const refusePlace = (when: () => boolean) => {
    const answer = mock.request.getMockImplementation() ?? mock.defaultRequest;
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "jira_list_issues" && request.cursor !== null && when()) {
        throw new ReinRequestError(protoError("conflict", "The list is another one now."));
      }
      return answer(request);
    });
  };
  const places = () =>
    requestsOfType("jira_list_issues").map((request) => (request as { cursor?: unknown }).cursor);

  it("starts again at the first page when the computer refuses to go on from the last one", async () => {
    render(<IssuesPage />);
    await screen.findByText("Printer is on fire of jira_1");
    let refusals = 0;
    refusePlace(() => {
      refusals += 1;
      return refusals === 1;
    });
    const before = places().length;
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    expect(await screen.findByText("Older ticket of jira_1")).toBeTruthy();
    expect(screen.getByText("Printer is on fire of jira_1")).toBeTruthy();
    expect(places().slice(before)).toEqual(["page-2", null, "page-2"]);
  });

  it("lists the new project when the old one's place is refused", async () => {
    render(<IssuesPage />);
    await screen.findByText("Printer is on fire of jira_1");
    remap();
    refusePlace(() => true);
    const before = places().length;
    fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
    expect(await screen.findByText("Printer is on fire of jira_2")).toBeTruthy();
    expect(screen.queryByText(/of jira_1/)).toBeNull();
    expect(places().slice(before)).toEqual(["page-2", null]);
  });

  it("is listed as before by a daemon that does not say where it read", async () => {
    says = false;
    render(<IssuesPage />);
    expect(await screen.findByText("Printer is on fire of jira_1")).toBeTruthy();
  });
});

describe("saved filters", () => {
  const crashes: SavedIssueFilter = {
    id: "flt_1",
    name: "Crashes",
    filter: "closed",
    query: "crash",
  };

  async function openMenu() {
    fireEvent.click(await screen.findByRole("button", { name: "Saved filters" }));
    return screen.findByRole("menu");
  }

  it("lists every tracker with the chosen filter's state and search in one query", async () => {
    mock.state.filters = [crashes];
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    mock.request.mockClear();
    fireEvent.click(within(await openMenu()).getByRole("menuitemradio", { name: "Crashes" }));
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(1));
    expect(requestsOfType("forge_list_issues")[0]).toMatchObject({
      filter: "closed",
      query: "crash",
    });
    expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Search issues" }).value).toBe(
      "crash",
    );
  });

  it("opens the save dialog from the keyboard", async () => {
    mock.state.filters = [];
    render(<IssuesPage />);
    const trigger = await screen.findByRole("button", { name: "Saved filters" });
    trigger.focus();
    await act(async () => {
      fireEvent.keyDown(trigger, { key: "ArrowDown" });
    });
    const save = await screen.findByRole("menuitem", { name: "Save this filter…" });
    await waitFor(() => expect(document.activeElement).toBe(save));
    await act(async () => {
      fireEvent.keyDown(save, { key: "Enter" });
    });
    expect(await screen.findByRole("dialog", { name: "Save filter" })).toBeTruthy();
  });

  it("saves what the page lists, and replaces a filter whose name is taken", async () => {
    mock.state.filters = [crashes];
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(within(await openMenu()).getByRole("menuitem", { name: "Save this filter…" }));
    const dialog = await screen.findByRole("dialog", { name: "Save filter" });
    const name = within(dialog).getByLabelText("Name");
    fireEvent.change(name, { target: { value: "Mine" } });
    expect(within(dialog).getByRole("button", { name: "Save" })).toBeTruthy();
    fireEvent.change(name, { target: { value: "crashes" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Replace" }));
    await waitFor(() =>
      expect(requestsOfType("save_issue_filter")[0]).toEqual({
        type: "save_issue_filter",
        filter_id: "flt_1",
        name: "crashes",
        filter: "open",
        query: null,
      }),
    );
  });

  it("deletes the filter in use", async () => {
    mock.state.filters = [{ ...crashes, filter: "open", query: null }];
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(within(await openMenu()).getByRole("menuitem", { name: "Delete “Crashes”" }));
    await waitFor(() =>
      expect(requestsOfType("delete_issue_filter")[0]).toMatchObject({ filter_id: "flt_1" }),
    );
    expect(within(await openMenu()).queryByRole("menuitemradio")).toBeNull();
  });

  it("is not offered by a daemon that keeps no filters", async () => {
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    expect(screen.queryByRole("button", { name: "Saved filters" })).toBeNull();
  });
});

describe("Jira on the issues page", () => {
  it("lists the project's Jira issues beside its forge issues and pages them", async () => {
    mock.state.jira = true;
    render(<IssuesPage />);
    const group = await screen.findByRole("region", { name: "Jira · acme.atlassian.net" });
    expect(within(group).getByText("OPS-1")).toBeTruthy();
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    fireEvent.click(within(group).getByRole("button", { name: "Load more" }));
    expect(await screen.findByText("Older ticket")).toBeTruthy();
    expect(requestsOfType("jira_list_issues").at(-1)).toMatchObject({
      project_id: "proj_1",
      cursor: "page-2",
    });
  });

  it("says nothing about Jira when the daemon does not know it", async () => {
    render(<IssuesPage />);
    expect(await screen.findByText("GitHub · alice")).toBeTruthy();
    expect(screen.queryByText("unknown request")).toBeNull();
    expect(screen.queryByText(/^Jira/)).toBeNull();
  });
});

describe("a change that is no longer about what is on screen", () => {
  it("is not sent once another computer is in front", async () => {
    mock.state.linked = false;
    await openIssue();
    const other = vi.fn(mock.defaultRequest);
    // The page has not drawn that yet: its buttons are still on.
    mock.inUse.client = { ...mock.client, request: other };
    vi.mocked(pushToast).mockClear();
    fireEvent.click(screen.getByRole("button", { name: "Close issue" }));
    fireEvent.click(screen.getByRole("button", { name: /Link/ }));
    fireEvent.change(screen.getByLabelText("New comment"), { target: { value: "Here" } });
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    fireEvent.change(screen.getByLabelText("Issue title"), { target: { value: "Another" } });
    fireEvent.blur(screen.getByLabelText("Issue title"));
    await waitFor(() => expect(pushToast).toHaveBeenCalledTimes(4));
    for (const request of [mock.request, other]) {
      const types = request.mock.calls.map(([body]) => (body as ClientRequest).type);
      for (const write of ["forge_update_issue", "link_issue", "forge_comment_issue"]) {
        expect(types).not.toContain(write);
      }
    }
    // The words are still there.
    expect(screen.getByLabelText<HTMLTextAreaElement>("New comment").value).toBe("Here");
  });

  describe("asks one computer for every page, whichever is in front by the next", () => {
    /** Another computer comes to the front as `first` answers; the page has not drawn that yet. */
    function switchAfter(first: (request: ClientRequest) => boolean, refuse = false) {
      const other = vi.fn(mock.defaultRequest);
      mock.request.mockClear();
      mock.request.mockImplementation(async (request: ClientRequest) => {
        if (refuse && request.type === "forge_update_issue") {
          throw new ReinRequestError(protoError("conflict", "Somebody changed the title."));
        }
        const answer = await mock.defaultRequest(request);
        if (first(request)) mock.inUse.client = { ...mock.client, request: other };
        return answer;
      });
      const field = screen.getByLabelText("Issue title");
      fireEvent.change(field, { target: { value: "Mine" } });
      fireEvent.blur(field);
      return other;
    }

    it("for an issue's comments", async () => {
      resetTracker({ commentsCursor: "2" });
      await openIssue();
      fireEvent.click(await screen.findByRole("button", { name: "Load more comments" }));
      await screen.findByText("Also on Linux.");
      const other = switchAfter(
        (request) => request.type === "forge_list_issue_comments" && request.cursor === null,
        true,
      );
      await waitFor(() =>
        expect(
          requestsOfType("forge_list_issue_comments").map(
            (value) => value.type === "forge_list_issue_comments" && value.cursor,
          ),
        ).toEqual([null, "2"]),
      );
      expect(other).not.toHaveBeenCalled();
    });

    it("for the list", async () => {
      resetTracker({ hasMore: { widget: true } });
      await openIssue();
      fireEvent.click(screen.getByRole("button", { name: "Load more" }));
      await screen.findByText("Stale page row");
      const other = switchAfter(
        (request) => request.type === "forge_list_issues" && request.page === 1,
      );
      await waitFor(() =>
        expect(
          requestsOfType("forge_list_issues").map(
            (value) => value.type === "forge_list_issues" && value.page,
          ),
        ).toEqual([1, 2]),
      );
      expect(other).not.toHaveBeenCalled();
    });
  });
});

describe("a second visit", () => {
  /** Holds one request type until it is let go. */
  function hold(type: ClientRequest["type"]) {
    const waiting: Array<() => void> = [];
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === type) await new Promise<void>((resolve) => waiting.push(resolve));
      return mock.defaultRequest(request);
    });
    return () =>
      act(async () => {
        for (const go of waiting.splice(0)) go();
      });
  }

  it("draws the last rows, filter and search at once, and says they are read again", async () => {
    render(<IssuesPage />);
    await screen.findByText("#12");
    fireEvent.click(screen.getByRole("radio", { name: "Closed" }));
    await screen.findByText("#12");
    cleanup();

    const go = hold("forge_list_issues");
    render(<IssuesPage />);
    expect(screen.getByText("#12")).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Closed" }).getAttribute("aria-checked")).toBe("true");
    await waitFor(() => expect(screen.getByRole("status").textContent).toBe("Refreshing…"));
    await waitFor(() => expect(requestsOfType("forge_list_issues").length).toBeGreaterThan(2));
    await go();
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    expect(screen.getByText("#12")).toBeTruthy();
  });

  it("shows an issue read before at once, with nothing to change until it is read again", async () => {
    await openIssue();
    cleanup();
    const go = hold("forge_get_issue");
    render(<IssuesPage />);
    fireEvent.click(screen.getByRole("button", { name: /Dark mode flickers/ }));
    expect(screen.getByText("The list flashes.")).toBeTruthy();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
    expect(screen.queryByLabelText("New comment")).toBeNull();
    expect(screen.queryByRole("button", { name: "Close issue" })).toBeNull();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: /Link/ }).disabled).toBe(true);
    await go();
    expect(await screen.findByLabelText("Issue title")).toBeTruthy();
  });

  /** From now on `type` is refused, but only once that is let go. */
  function refuseLater(type: ClientRequest["type"]) {
    let refuse = () => {};
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type !== type) return mock.defaultRequest(request);
      await refused;
      throw new ReinRequestError(protoError("forbidden", "No access."));
    });
    return () => act(async () => refuse());
  }

  it("takes an issue off the screen that the visit before is refused, and asks again", async () => {
    await openIssue();
    cleanup();
    const row = () => screen.getByRole("button", { name: /Dark mode flickers/ });
    const refuse = refuseLater("forge_get_issue");
    const before = requestsOfType("forge_get_issue").length;
    render(<IssuesPage />);
    fireEvent.click(row());
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(before + 1));
    cleanup();

    // This visit's own read does not answer, so nothing else would take it away.
    hold("forge_get_issue");
    render(<IssuesPage />);
    fireEvent.click(row());
    expect(screen.getByText("The list flashes.")).toBeTruthy();
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(before + 2));
    await refuse();
    expect(screen.queryByText("The list flashes.")).toBeNull();
    await waitFor(() => expect(requestsOfType("forge_get_issue")).toHaveLength(before + 3));
  });

  it("takes an issue off the screen whose comments are refused after its own read failed", async () => {
    await openIssue();
    cleanup();
    const refuse = refuseLater("forge_list_issue_comments");
    const served = mock.request.getMockImplementation() ?? mock.defaultRequest;
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_get_issue") throw new Error("The tracker is busy.");
      return served(request);
    });
    render(<IssuesPage />);
    fireEvent.click(screen.getByRole("button", { name: /Dark mode flickers/ }));
    // A failure in passing leaves what was read before.
    expect(await screen.findByText(/The tracker is busy/)).toBeTruthy();
    expect(screen.getByText("The list flashes.")).toBeTruthy();
    await refuse();
    expect(screen.queryByText("The list flashes.")).toBeNull();
    expect(screen.getByText(/No access/)).toBeTruthy();
  });

  /** What another window stores as the project's account. */
  const chosenElsewhere = (accountId: string) => {
    const key = "rein:issues:project-accounts";
    window.localStorage.setItem(key, JSON.stringify({ proj_1: accountId }));
    return key;
  };

  it("shows nothing of an account that another window replaced since, rows or open issue", async () => {
    resetTracker({ accounts: [account(), account({ account_id: "acct_2", username: "bob" })] });
    await openIssue();
    // The same visit, so that the open issue is remembered as well.
    mock.state.ui.route = { kind: "placeholder", surface: "issues" };
    cleanup();
    chosenElsewhere("acct_2");
    const go = hold("forge_list_issues");
    render(<IssuesPage />);
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByText("The list flashes.")).toBeNull();
    await waitFor(() =>
      expect(requestsOfType("forge_list_issues").at(-1)).toMatchObject({ account_id: "acct_2" }),
    );
    await go();
    fireEvent.click(await screen.findByRole("button", { name: /Dark mode flickers/ }));
    await waitFor(() =>
      expect(requestsOfType("forge_get_issue").at(-1)).toMatchObject({ account_id: "acct_2" }),
    );
  });

  const TWO_ACCOUNTS = [account(), account({ account_id: "acct_2", username: "bob" })];
  /** Another window picks an account while this page is open. */
  const chooseElsewhere = (accountId: string) => {
    const key = chosenElsewhere(accountId);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key }));
    });
  };

  it("never writes as an account that was replaced while the issue's project was hidden", async () => {
    resetTracker({ accounts: TWO_ACCOUNTS });
    await openIssue();
    const box = await screen.findByLabelText("New comment");
    fireEvent.change(box, { target: { value: "As alice" } });
    const toggle = async () => {
      if (!screen.queryByRole("menuitemcheckbox", { name: "widget" })) {
        fireEvent.pointerDown(screen.getByRole("button", { name: "Projects", hidden: true }), {
          button: 0,
          pointerType: "mouse",
        });
      }
      fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "widget" }));
    };
    const post = () =>
      screen.queryByRole<HTMLButtonElement>("button", { name: "Comment", hidden: true });
    expect(post()?.disabled).toBe(false);

    // Hidden, it stays to be read: nothing on the page reads there any more.
    await toggle();
    expect(screen.getByText("Reproduced.")).toBeTruthy();
    expect(post()?.disabled).toBe(true);
    chooseElsewhere("acct_2");
    expect(post()?.disabled).toBe(true);

    await toggle();
    await waitFor(() => expect(screen.queryByText("Reproduced.")).toBeNull());
    expect(post()).toBeNull();
    expect(requestsOfType("forge_comment_issue")).toHaveLength(0);
  });

  it("only shows a Linear issue whose project was hidden, though another one has its account", async () => {
    const [first] = mock.state.projects;
    if (!first) throw new Error("no project");
    const mapping = (project_id: string, team_id: string) => ({
      project_id,
      account_id: "lin_1",
      team_id,
      team_key: team_id,
      team_name: team_id,
    });
    resetTracker({
      ...ENG_TEAM,
      projects: [first, { ...first, id: "proj_2", path: "/work/copy", name: "copy" }],
      repos: {},
      mappings: [mapping("proj_1", "team_1"), mapping("proj_2", "team_2")],
    });
    render(<IssuesPage />);
    fireEvent.click(await screen.findByRole("button", { name: /Rate limit the import/ }));
    const box = await screen.findByLabelText("New comment");
    fireEvent.change(box, { target: { value: "As this account" } });
    const post = () =>
      screen.getByRole<HTMLButtonElement>("button", { name: "Comment", hidden: true });
    expect(post().disabled).toBe(false);
    fireEvent.pointerDown(screen.getByRole("button", { name: "Projects" }), {
      button: 0,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "widget" }));
    expect(post().disabled).toBe(true);
  });

  it("counts a project without a choice for the account it is read with", async () => {
    const [first] = mock.state.projects;
    if (!first) throw new Error("no project");
    // The second project reads the same repository with the first account, bob's.
    resetTracker({
      projects: [first, { ...first, id: "proj_2", path: "/work/copy", name: "copy" }],
      repos: { "/work/widget": repo, "/work/copy": repo },
      accounts: [...TWO_ACCOUNTS].reverse(),
    });
    chosenElsewhere("acct_1");
    render(<IssuesPage />);
    const alice = await screen.findByRole("region", { name: "GitHub · alice" });
    fireEvent.click(within(alice).getByRole("button", { name: /Dark mode flickers/ }));
    await screen.findByLabelText("New comment");
    chooseElsewhere("acct_2");
    expect(screen.queryByLabelText("New comment")).toBeNull();
    expect(screen.queryByText("GitHub · alice")).toBeNull();
  });

  it("does not open an issue that was filed as the account before", async () => {
    resetTracker({ accounts: TWO_ACCOUNTS });
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    mock.request.mockImplementation(async (request: ClientRequest) => {
      if (request.type === "forge_create_issue") await answered;
      return mock.defaultRequest(request);
    });
    render(<IssuesPage />);
    await screen.findByText("GitHub · alice");
    fireEvent.click(await screen.findByRole("button", { name: "New issue" }));
    const dialog = await screen.findByRole("dialog", { name: "New issue" });
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Overlap" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Create issue" }));
    await waitFor(() => expect(requestsOfType("forge_create_issue")).toHaveLength(1));
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    chooseElsewhere("acct_2");
    await screen.findByText("GitHub · bob");

    const lists = requestsOfType("forge_list_issues").length;
    await act(async () => answer());
    // It is on the tracker, so the list is read again. It is alice's to open, not bob's.
    await waitFor(() => expect(requestsOfType("forge_list_issues").length).toBeGreaterThan(lists));
    expect(requestsOfType("forge_get_issue")).toHaveLength(0);
  });

  it("goes on with the account that another window chooses while the page is open", async () => {
    resetTracker({ accounts: TWO_ACCOUNTS });
    await openIssue();
    hold("forge_list_issues");
    chooseElsewhere("acct_2");
    expect(screen.queryByText("#12")).toBeNull();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
    await waitFor(() =>
      expect(requestsOfType("forge_list_issues").at(-1)).toMatchObject({ account_id: "acct_2" }),
    );
  });

  it("takes the rows off the screen that the visit before is refused, and asks again", async () => {
    render(<IssuesPage />);
    await screen.findByText("#12");
    cleanup();
    const refuse = refuseLater("forge_list_issues");
    const before = requestsOfType("forge_list_issues").length;
    render(<IssuesPage />);
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(before + 1));
    cleanup();

    const go = hold("forge_list_issues");
    render(<IssuesPage />);
    expect(screen.getByText("#12")).toBeTruthy();
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(before + 2));
    await refuse();
    expect(screen.queryByText("#12")).toBeNull();
    await waitFor(() => expect(requestsOfType("forge_list_issues")).toHaveLength(before + 3));
    await go();
    expect(await screen.findByText("#12")).toBeTruthy();
  });

  it("opens an issue never read before with its row's title", async () => {
    render(<IssuesPage />);
    const row = await screen.findByRole("button", { name: /Dark mode flickers/ });
    hold("forge_get_issue");
    fireEvent.click(row);
    expect(screen.getByRole("heading", { name: "Dark mode flickers" })).toBeTruthy();
  });

  it("drops rows of an account that may do something else now", async () => {
    render(<IssuesPage />);
    await screen.findByText("#12");
    cleanup();
    mock.state.accounts = [account({ scopes: ["read"] })];
    hold("forge_list_issues");
    render(<IssuesPage />);
    expect(screen.getByText("#12")).toBeTruthy();
    await waitFor(() => expect(screen.queryByText("#12")).toBeNull());
  });

  it.each([
    ["keeps the open issue when only the layout changes", "issues", true],
    ["starts at the list after a visit elsewhere", "usage", false],
  ])("%s", async (_what, surface, kept) => {
    await openIssue();
    mock.state.ui.route = { kind: "placeholder", surface };
    cleanup();
    render(<IssuesPage />);
    const title = () => screen.queryByRole("heading", { name: "Dark mode flickers" });
    expect(title() !== null).toBe(kept);
  });

  it("asks at most four projects for their remote at once", async () => {
    resetTracker({
      projects: Array.from({ length: 9 }, (_, index) => ({
        id: `proj_${index}`,
        host: "host_local",
        path: `/work/${index}`,
        name: `p${index}`,
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      })),
    });
    const go = hold("forge_detect_repo");
    render(<IssuesPage />);
    await waitFor(() => expect(requestsOfType("forge_detect_repo")).toHaveLength(4));
    await act(async () => undefined);
    expect(requestsOfType("forge_detect_repo")).toHaveLength(4);
    await go();
    await waitFor(() => expect(requestsOfType("forge_detect_repo")).toHaveLength(8));
  });
});
