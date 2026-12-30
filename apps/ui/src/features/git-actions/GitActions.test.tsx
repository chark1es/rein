// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GitPushTarget, GitThreadStatus, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const request = vi.hoisted(() => vi.fn());
const pushToast = vi.hoisted(() => vi.fn());
const openExternalUrl = vi.hoisted(() => vi.fn(async () => {}));

/** The computer in front (null: the only one) and the one whose client is asked. */
const front = vi.hoisted(() => ({ focus: null as string | null, asked: [] as string[] }));
/** The one client of the computer in front, as the app keeps it. */
const client = vi.hoisted(() => ({
  request: (...args: unknown[]) => request(...args),
  workspaceUpdatesSupported: true,
}));
const openThread = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  onClientChange: () => () => {},
  onMachineReady: () => () => {},
  clientFor: (machine: string) => ({
    request: (...args: unknown[]) => {
      front.asked.push(machine);
      return request(...args);
    },
  }),
  useApp: (select: (state: unknown) => unknown) => select({ focus: front.focus }),
  pushToast,
  onAppEvent: () => () => {},
  navigate: vi.fn(),
  openThread,
}));
vi.mock("@/lib/platform/openExternal", () => ({ openExternalUrl }));

import { CreatePullRequestDialog } from "@/components/thread/GitActionsDialog";
import { noteMissingWorktree } from "@/features/worktrees/missingWorktree";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { deliverWorkspaceUpdate } from "@/lib/client/workspaceUpdates";

import { GitActions } from "./GitActions";
import { clearCommitDraft, editCommitDraft, gitThreadKey, sentCommitDraft } from "./store";

await ensureNamespaces(["dialogs", "pullRequests"]);

const EMPTY = { count: 0, paths: [], truncated: false };

const REPO = { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" };

const URL = "https://github.com/acme/widget.git";

const TARGET: GitPushTarget = {
  remote: "origin",
  url: URL,
  repo: REPO as GitPushTarget["repo"],
  branch: "feature/widget",
  remote_branch_exists: false,
  ahead: 0,
  behind: 0,
  default_branch: "main",
  ahead_of_default: 0,
};

const DIRTY: GitThreadStatus = {
  branch: "feature/widget",
  upstream: null,
  ahead: 0,
  behind: 0,
  staged: EMPTY,
  unstaged: { count: 1, paths: ["src/widget.ts"], truncated: false },
  untracked: { count: 1, paths: ["src/new.ts"], truncated: false },
  operation: null,
  default_branch: "main",
  remote_count: 1,
  push_target: TARGET,
};

/** A status with its push target changed. */
function retarget(status: GitThreadStatus, overrides: Partial<GitPushTarget>): GitThreadStatus {
  return { ...status, push_target: { ...TARGET, ...status.push_target, ...overrides } };
}

/** The status of a feature branch, or of a daemon that makes no branches. */
function withoutSuggestion({ suggested_branch: _, ...status }: GitThreadStatus): GitThreadStatus {
  return status;
}

const COMMITTED_STATUS: GitThreadStatus = retarget(
  { ...DIRTY, unstaged: EMPTY, untracked: EMPTY },
  { ahead_of_default: 1 },
);

const PUSHED_STATUS: GitThreadStatus = retarget(
  { ...COMMITTED_STATUS, upstream: "origin/feature/widget" },
  { remote_branch_exists: true },
);

const PINNED = { branch: "feature/widget", push_remote: "origin", push_url: URL };

const OPEN_PR = {
  repo: REPO,
  number: 12,
  title: "Add the widget",
  state: "open",
  head_branch: "feature/widget",
  base_branch: "main",
  web_url: "https://github.com/acme/widget/pull/12",
};

const THREAD = {
  thread_id: "th_1",
  title: "Add the widget",
  workspace_path: "/work/widget",
  branch: "feature/widget",
  last_activity: "2026-12-05T10:00:00Z",
  agent_state: "done",
} as unknown as ThreadSummary;

/** What a thread's next commit is kept under. */
const draftOf = (id: string) => gitThreadKey({ ...THREAD, thread_id: id });

type Body = { type: string; [key: string]: unknown };

/** A fake daemon: a git workspace and a GitHub account, scripted per test. */
function daemon({
  status = DIRTY,
  prs = [] as unknown[] | (() => unknown[]),
  message = "Add the widget",
  messageFallback = false,
  prText = { title: "Add the widget", body: "It helps." } as {
    title: string;
    body: string;
    fallback?: boolean;
  },
  remotes = [
    { remote: "origin", repo: REPO, url: "https://github.com/acme/widget.git" },
  ] as unknown[],
  repoInfo = null as unknown,
  fetched = null as GitThreadStatus | null,
  fail = {} as Partial<Record<string, string>>,
}: {
  status?: GitThreadStatus;
  prs?: unknown[] | (() => unknown[]);
  message?: string;
  messageFallback?: boolean;
  prText?: { title: string; body: string; fallback?: boolean };
  remotes?: unknown[];
  /** What the forge says about the push repository; not a fork by default. */
  repoInfo?: unknown;
  /** The status once the remote was fetched; the same one by default. */
  fetched?: GitThreadStatus | null;
  fail?: Partial<Record<string, string>>;
} = {}) {
  let current = status;
  request.mockImplementation(async (body: Body) => {
    const failure = fail[body.type];
    if (failure) throw new Error(failure);
    switch (body.type) {
      case "git_status":
        return { type: "git_status", status: current };
      case "git_fetch":
        current = fetched ?? current;
        return { type: "git_status", status: current };
      case "git_pull":
        current = retarget(current, { behind: 0 });
        return { type: "git_status", status: current };
      case "git_create_branch":
        current = retarget(
          { ...withoutSuggestion(current), branch: String(body.name) },
          { branch: String(body.name), remote_branch_exists: false, ahead: 0, ahead_of_default: 1 },
        );
        return { type: "git_status", status: current };
      case "forge_detect_repo":
        return { type: "forge_repos", repos: remotes };
      case "forge_list_accounts":
        return {
          type: "forge_accounts",
          accounts: [{ account_id: "a1", forge: "github", base_url: "https://github.com" }],
          capabilities: [],
        };
      case "forge_repo_info":
        return {
          type: "forge_repo_info",
          info: repoInfo ?? { repo: body.repo, default_branch: "main", parent: null },
        };
      case "forge_list_prs":
        return {
          type: "forge_prs",
          prs: typeof prs === "function" ? prs() : prs,
          page: 1,
          has_more: false,
        };
      case "generate_git_commit_message":
        // A daemon asked for a fallback answers with plain words, never empty.
        return { type: "generated_commit_message", message, fallback: messageFallback };
      case "git_commit":
        current = COMMITTED_STATUS;
        return {
          type: "git_committed",
          result: {
            commit: "abc1234def",
            short_commit: "abc1234",
            subject: String(body.message).split("\n")[0],
            status: current,
          },
        };
      case "git_push":
        current = PUSHED_STATUS;
        return {
          type: "git_pushed",
          result: { branch: "feature/widget", upstream: "origin/feature/widget", status: current },
        };
      case "generate_pull_request_text":
        return { type: "generated_pull_request_text", ...prText };
      case "forge_open_pr":
        return { type: "forge_pr_opened", pr: { summary: OPEN_PR } };
      default:
        throw new Error(`unexpected ${body.type}`);
    }
  });
}

/** The writes the button sent, in order (reads left out). */
function writes(): string[] {
  const reads = new Set([
    "git_status",
    "git_fetch",
    "forge_detect_repo",
    "forge_list_accounts",
    "forge_list_prs",
    "forge_repo_info",
  ]);
  return request.mock.calls.map(([body]) => (body as Body).type).filter((type) => !reads.has(type));
}

function renderButton() {
  const onPanelOpenChange = vi.fn();
  const view = render(
    <GitActions
      summary={THREAD}
      showButton
      panelOpen={false}
      onPanelOpenChange={onPanelOpenChange}
    />,
  );
  return { ...view, onPanelOpenChange };
}

/** The button beside a panel it can open, as in the thread header. */
function WithPanel() {
  const [open, setOpen] = useState(false);
  return <GitActions summary={THREAD} showButton panelOpen={open} onPanelOpenChange={setOpen} />;
}

describe("GitActions button", () => {
  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    openExternalUrl.mockClear();
    clearCommitDraft(draftOf("th_1"));
  });

  afterEach(cleanup);

  it("commits, pushes and opens a PR in one click, then links the PR", async () => {
    daemon();
    renderButton();
    const button = await screen.findByRole("button", { name: "Commit, push & PR" });
    fireEvent.click(button);

    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Opened acme/widget#12.", variant: "success" }),
      ),
    );
    expect(writes()).toEqual([
      "generate_git_commit_message",
      "git_commit",
      "git_push",
      "generate_pull_request_text",
      "forge_open_pr",
    ]);
    // Every write is pinned to the branch and push remote the chain was
    // decided from; the daemon refuses it once the workspace moves.
    const pinned = PINNED;
    const generate = request.mock.calls.find(
      ([body]) => body.type === "generate_git_commit_message",
    )?.[0];
    expect(generate).toMatchObject({ include_unstaged: true, fallback: true, expect: pinned });
    const commit = request.mock.calls.find(([body]) => body.type === "git_commit")?.[0];
    expect(commit).toMatchObject({
      message: "Add the widget",
      include_unstaged: true,
      expect: pinned,
    });
    const push = request.mock.calls.find(([body]) => body.type === "git_push")?.[0];
    expect(push).toMatchObject({ set_upstream: true });
    // This daemon names no commit, so nothing is made up for it.
    expect(push.expect).toEqual(pinned);
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({
      title: "Add the widget",
      body: "It helps.",
      base: "main",
      repo: REPO,
      draft: false,
      expect: pinned,
    });

    const toast = pushToast.mock.calls.at(-1)?.[0];
    toast.action.onClick();
    expect(openExternalUrl).toHaveBeenCalledWith(OPEN_PR.web_url);
  });

  it("stops at the failing push, names it, and says the commit was kept", async () => {
    daemon({ fail: { git_push: "the remote rejected the push: pre-receive hook declined" } });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));

    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Push failed", variant: "error" }),
      ),
    );
    const toast = pushToast.mock.calls.at(-1)?.[0];
    expect(toast.description).toContain("pre-receive hook declined");
    expect(toast.description).toContain("Committed abc1234; it was not pushed.");
    expect(writes()).toEqual(["generate_git_commit_message", "git_commit", "git_push"]);
  });

  it("checks status after a lost push reply without claiming the push failed", async () => {
    daemon({ fail: { git_push: "connection closed" } });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() => {
      const toast = pushToast.mock.calls.at(-1)?.[0];
      expect(toast?.description).toContain("The push may have landed");
      expect(toast?.description).not.toContain("it was not pushed");
      const sent = request.mock.calls.map(([body]) => body.type);
      expect(sent.lastIndexOf("git_status")).toBeGreaterThan(sent.indexOf("git_push"));
    });
  });

  /** Dirty `main` of a daemon that can make a branch, two commits unpushed. */
  const ON_MAIN: GitThreadStatus = retarget(
    { ...DIRTY, branch: "main", suggested_branch: "rein/add-the-widget" },
    { branch: "main", remote_branch_exists: true, ahead: 2, ahead_of_default: null },
  );

  it.each([true, false])("warns of the extra commit from Push (truncated %s)", async (cut) => {
    // The same file is staged and unstaged. It counts once beside the new file.
    const untracked = cut
      ? { ...ON_MAIN.untracked, count: 300, truncated: true }
      : ON_MAIN.untracked;
    const words = cut
      ? "also commits your changed and new files"
      : "also commits your 2 changed and new files";
    daemon({ status: { ...ON_MAIN, staged: ON_MAIN.unstaged, untracked } });
    renderButton();
    await screen.findByRole("button", { name: "Commit & push" });
    fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /^Push/ }));
    await screen.findByRole("button", { name: "Create branch & open PR" });
    expect(screen.getByText(/Your 2 unpushed commits go along/).textContent).toContain(words);
    expect(writes()).toEqual([]);
  });

  it("asks again before committing a file added by a checkout hook", async () => {
    daemon({ status: ON_MAIN });
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    request.mockImplementation(async (body: Body) => {
      const reply = (await answer(body)) as { status: GitThreadStatus };
      if (body.type === "git_create_branch") {
        reply.status.untracked = { count: 1, paths: ["hook.log"], truncated: false };
      }
      return reply;
    });
    render(<WithPanel />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    fireEvent.click(await screen.findByRole("button", { name: "Create branch & open PR" }));
    await screen.findByText(/Review the files on the new branch/);
    expect(screen.getByText("hook.log")).toBeTruthy();
    expect(writes()).toEqual(["git_create_branch"]);
  });

  it.each([
    { before: "one", after: "two", review: true },
    { before: "one", after: "one", review: false },
    { before: undefined, after: undefined, review: true },
  ])(
    "checks files past the first 100 after checkout ($before → $after)",
    async ({ before, after, review }) => {
      const cut = (digest?: string) => ({
        count: 101,
        paths: Array.from({ length: 100 }, (_, i) => `file-${i}`),
        truncated: true,
        ...(digest ? { digest } : {}),
      });
      daemon({ status: { ...ON_MAIN, untracked: cut(before) } });
      const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
      request.mockImplementation(async (body: Body) => {
        const reply = (await answer(body)) as { status: GitThreadStatus };
        if (body.type === "git_create_branch") reply.status.untracked = cut(after);
        return reply;
      });
      render(<WithPanel />);
      fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
      fireEvent.click(await screen.findByRole("button", { name: "Create branch & open PR" }));
      if (review) {
        await screen.findByText(/Review the files on the new branch/);
        expect(writes()).toEqual(["git_create_branch"]);
      } else {
        await waitFor(() => expect(writes()).toContain("forge_open_pr"));
      }
    },
  );

  it("takes work off the default branch: new branch, commit, push and PR", async () => {
    daemon({ status: ON_MAIN });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    const name = (await screen.findByLabelText(/New branch/)) as HTMLInputElement;
    expect(name.value).toBe("rein/add-the-widget");
    expect(screen.getByText(/Your 2 unpushed commits go along/)).toBeTruthy();
    expect(screen.queryByText(/also commits your/)).toBeNull();
    fireEvent.change(name, { target: { value: " widget " } });
    fireEvent.click(screen.getByRole("button", { name: "Create branch & open PR" }));

    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Opened acme/widget#12.", variant: "success" }),
      ),
    );
    expect(writes()).toEqual([
      "git_create_branch",
      "generate_git_commit_message",
      "git_commit",
      "git_push",
      "generate_pull_request_text",
      "forge_open_pr",
    ]);
    const sent = (type: string) =>
      request.mock.calls.find(([body]) => (body as Body).type === type)?.[0];
    expect(sent("git_create_branch")).toMatchObject({
      name: "widget",
      expect: { ...PINNED, branch: "main" },
    });
    // Every write after it is pinned to the new branch, never to main.
    for (const type of ["git_commit", "git_push", "forge_open_pr"]) {
      expect(sent(type)).toMatchObject({ expect: { ...PINNED, branch: "widget" } });
    }
    expect(sent("forge_open_pr")).toMatchObject({ base: "main" });
  });

  it("runs nothing when the branch could not be created", async () => {
    daemon({ status: ON_MAIN, fail: { git_create_branch: "an agent is working here" } });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    fireEvent.click(await screen.findByRole("button", { name: "Create branch & open PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Could not create the branch",
          description: "an agent is working here",
        }),
      ),
    );
    expect(writes()).toEqual(["git_create_branch"]);
  });

  it("offers no new branch to an older daemon or without a forge account", async () => {
    daemon({ status: withoutSuggestion(ON_MAIN) });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByRole("button", { name: "Push to main" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Create branch & open PR" })).toBeNull();
    cleanup();

    daemon({ status: ON_MAIN, fail: { forge_list_accounts: "no account" } });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByRole("button", { name: "Push to main" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Create branch & open PR" })).toBeNull();
  });

  it("fetches behind the status on focus, then pulls a branch that is behind", async () => {
    const clean = retarget({ ...PUSHED_STATUS, can_pull: true }, { ahead_of_default: 0 });
    daemon({ status: clean, fetched: retarget(clean, { behind: 3 }) });
    renderButton();
    await screen.findByRole("button", { name: "Git action options" });
    await waitFor(() => expect(request).toHaveBeenCalled());
    expect(request.mock.calls.some(([body]) => body.type === "git_fetch")).toBe(false);
    fireEvent.focus(window);
    fireEvent.click(await screen.findByRole("button", { name: "Pull" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Pulled feature/widget from origin/feature/widget.",
          variant: "success",
        }),
      ),
    );
    const pull = request.mock.calls.find(([body]) => body.type === "git_pull")?.[0];
    expect(pull).toMatchObject({ expect: PINNED });
    fireEvent.focus(window);
    await waitFor(() => expect(request.mock.calls.at(-1)?.[0].type).not.toBe("git_pull"));
    expect(request.mock.calls.filter(([body]) => body.type === "git_fetch")).toHaveLength(1);
  });

  it("keeps the status when the fetch behind it fails", async () => {
    const clean = retarget({ ...PUSHED_STATUS, can_pull: true }, {});
    daemon({ status: clean, fail: { git_fetch: "offline" } });
    renderButton();
    await screen.findByRole("button", { name: "Create PR" });
    fireEvent.focus(window);
    await waitFor(() =>
      expect(request.mock.calls.some(([body]) => body.type === "git_fetch")).toBe(true),
    );
    expect(await screen.findByRole("button", { name: "Create PR" })).toBeTruthy();
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("leaves a removed worktree to the strip, and comes back with it", async () => {
    daemon({
      status: {
        ...DIRTY,
        missing_worktree: { path: "/w", branch: "feature/widget", restore: { state: "ready" } },
      },
    });
    renderButton();
    await waitFor(() => expect(request).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryAllByRole("button")).toHaveLength(0));
    daemon();
    act(() => noteMissingWorktree(THREAD.thread_id, null));
    expect(await screen.findByRole("button", { name: "Commit, push & PR" })).toBeTruthy();
  });

  it("reopens the panel with the message a hook turned down", async () => {
    daemon({ message: "", fail: { git_commit: "lint failed" } });
    render(<WithPanel />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    const field = () => screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    await screen.findByText(/generation is off/i);
    fireEvent.change(field(), { target: { value: "Typed by hand" } });
    const primary = () =>
      within(screen.getByRole("dialog")).getByRole("button", { name: "Commit, push & PR" });
    await waitFor(() => expect(primary().hasAttribute("disabled")).toBe(false));
    fireEvent.click(primary());

    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "Commit failed" })),
    );
    const toast = pushToast.mock.calls.at(-1)?.[0];
    expect(toast.action.label).toBe("Edit message");
    act(() => toast.action.onClick());
    expect((await screen.findByLabelText<HTMLTextAreaElement>("Commit message")).value).toBe(
      "Typed by hand",
    );
    expect(screen.getByRole("alert").textContent).toBe("lint failed");

    // The same chain goes on once the commit lands, and the draft is done.
    daemon({});
    await waitFor(() => expect(primary().hasAttribute("disabled")).toBe(false));
    fireEvent.click(primary());
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    const commit = request.mock.calls.filter(([body]) => body.type === "git_commit").at(-1)?.[0];
    expect(commit).toMatchObject({ message: "Typed by hand", include_unstaged: true });
  });

  it("views the PR that is already open instead of opening another", async () => {
    daemon({ status: PUSHED_STATUS, prs: [OPEN_PR] });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "View PR" }));
    expect(openExternalUrl).toHaveBeenCalledWith(OPEN_PR.web_url);
    expect(writes()).toEqual([]);
  });

  it("pushes and opens a PR for a clean branch that was never pushed", async () => {
    daemon({ status: COMMITTED_STATUS });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Push & create PR" }));
    await waitFor(() =>
      expect(writes()).toEqual(["git_push", "generate_pull_request_text", "forge_open_pr"]),
    );
  });

  it("commits in one click with plain words when no model can write them, and says so", async () => {
    daemon({
      message: "Update widget.ts and new.ts",
      messageFallback: true,
      prText: { title: "Update widget.ts and new.ts", body: "", fallback: true },
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Opened acme/widget#12.", variant: "success" }),
      ),
    );
    expect(writes()).toEqual([
      "generate_git_commit_message",
      "git_commit",
      "git_push",
      "generate_pull_request_text",
      "forge_open_pr",
    ]);
    const toast = pushToast.mock.calls.at(-1)?.[0];
    expect(toast.description).toContain("written from the changed files");
  });

  it("opens no second PR when one was opened since the button last asked", async () => {
    let lookups = 0;
    daemon({
      status: COMMITTED_STATUS,
      // The first answer predates a PR opened in the browser; the check made
      // right before creating one finds it.
      prs: () => (++lookups === 1 ? [] : [OPEN_PR]),
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Push & create PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "acme/widget#12 is already open.", variant: "info" }),
      ),
    );
    // The check runs after the text was written, right before the open.
    expect(writes()).toEqual(["git_push", "generate_pull_request_text"]);
  });

  it("opens no second PR beside one that an agent just opened into another base", async () => {
    let lookups = 0;
    daemon({
      status: COMMITTED_STATUS,
      prs: () => (++lookups === 1 ? [] : [{ ...OPEN_PR, number: 13, base_branch: "release" }]),
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Push & create PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "acme/widget#13 is already open." }),
      ),
    );
    expect(writes()).not.toContain("forge_open_pr");
  });

  it("says why the open failed when what is open merges into another base", async () => {
    let lookups = 0;
    daemon({
      status: COMMITTED_STATUS,
      prs: () => (++lookups < 3 ? [] : [{ ...OPEN_PR, number: 13, base_branch: "release" }]),
      fail: { forge_open_pr: "you may not open pull requests here" },
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Push & create PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Could not open the pull request",
          description: expect.stringContaining("you may not open pull requests here"),
        }),
      ),
    );
  });

  it("does not say that a commit failed when its answer was lost", async () => {
    daemon({ status: DIRTY });
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    request.mockImplementation(async (body: Body) => {
      if (body.type !== "git_commit") return answer(body);
      throw new ReinRequestError(clientProto("internal", "requestTimeout"));
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Could not confirm the result",
          description: expect.stringContaining("The commit may have been made."),
        }),
      ),
    );
    expect(writes()).not.toContain("git_push");
  });

  it("asks the forge again when the window regains focus", async () => {
    let open: unknown[] = [];
    daemon({ status: PUSHED_STATUS, prs: () => open });
    renderButton();
    await screen.findByRole("button", { name: "Create PR" });
    open = [OPEN_PR];
    fireEvent.focus(window);
    expect(await screen.findByRole("button", { name: "View PR" })).toBeTruthy();
    expect(writes()).toEqual([]);
  });

  it("opens the PR on the repository the push URL names, never a detected remote", async () => {
    // origin fetches the parent and pushes to a fork: the daemon's push
    // target names the fork, and that is the only repository used.
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    const forkUrl = "https://github.com/alice/fork.git";
    daemon({
      status: retarget(DIRTY, { repo: FORK as GitPushTarget["repo"], url: forkUrl }),
      remotes: [{ remote: "origin", repo: REPO, url: "https://github.com/acme/widget.git" }],
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({
      repo: FORK,
      expect: { branch: "feature/widget", push_remote: "origin", push_url: forkUrl },
    });
    expect(request.mock.calls.some(([body]) => body.type === "forge_detect_repo")).toBe(false);
  });

  // With Labs off the daemon still identifies a split origin, but sends
  // neither parent candidates nor counts_unknown.
  const splitOrigin = {
    fetch_url: "https://github.com/acme/parent.git",
    fetches_elsewhere: true,
  };

  it("pushes a feature branch without an extra question on a split origin with Labs off", async () => {
    daemon({ status: retarget(COMMITTED_STATUS, splitOrigin) });
    renderButton();
    await screen.findByRole("button", { name: "Push & create PR" });
    fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /^Push/ }));
    await waitFor(() => expect(writes()).toEqual(["git_push"]));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks before Create pull request in the menu pushes to a split origin", async () => {
    daemon({ status: retarget(COMMITTED_STATUS, splitOrigin) });
    renderButton();
    await screen.findByRole("button", { name: "Push & create PR" });
    fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /^Create/ }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByText(/may push feature\/widget/)).toBeTruthy();
    expect(writes()).toEqual([]);
  });

  it("keeps Create PR and asks about its possible push on a split origin with Labs off", async () => {
    daemon({ status: retarget(PUSHED_STATUS, splitOrigin) });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Create PR" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByText(/may push feature\/widget/)).toBeTruthy();
    expect(writes()).toEqual([]);
    fireEvent.click(dialog.getByRole("button", { name: "Create PR" }));
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    expect(request.mock.calls.some(([body]) => body.type === "forge_repo_info")).toBe(false);
  });

  it.each([false, true])("asks about a possible push (counts unknown: %s)", async (unknown) => {
    // origin pushes to alice/fork; `upstream` fetches acme/parent, and the
    // forge confirms it is the fork's parent.
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    const PARENT = { ...REPO, owner: "acme", repo: "parent" };
    const forkUrl = "https://github.com/alice/fork.git";
    daemon({
      status: retarget(PUSHED_STATUS, {
        counts_unknown: unknown,
        repo: FORK as GitPushTarget["repo"],
        url: forkUrl,
        pr_candidates: [
          {
            remote: "upstream",
            repo: PARENT as GitPushTarget["repo"] & object,
            default_branch: "main",
            ahead_of_default: 1,
          },
        ],
      }),
      repoInfo: {
        repo: FORK,
        default_branch: "main",
        parent: { repo: PARENT, default_branch: "main" },
      },
    });
    renderButton();
    const button = await screen.findByRole("button", { name: "Create PR into acme/parent" });
    // The forge was asked on the main project, for the fork's head.
    const lookup = request.mock.calls.find(([body]) => body.type === "forge_list_prs")?.[0];
    expect(lookup).toMatchObject({
      repo: PARENT,
      filter: { type: "by_branch", branch: "feature/widget", owner: "alice" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
    expect(await screen.findByText("Create pull request into acme/parent")).toBeTruthy();
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });

    fireEvent.click(button);
    if (unknown) {
      const dialog = within(await screen.findByRole("dialog"));
      expect(dialog.getByText(/may push feature\/widget/)).toBeTruthy();
      expect(writes()).toEqual([]);
      fireEvent.click(dialog.getByRole("button", { name: "Create PR into acme/parent" }));
    }
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({
      repo: PARENT,
      base: "main",
      expect: {
        branch: "feature/widget",
        push_remote: "origin",
        push_url: forkUrl,
        base_repo: PARENT,
      },
    });
    // The text is written against the main project's copy of its default.
    const text = request.mock.calls.find(
      ([body]) => body.type === "generate_pull_request_text",
    )?.[0];
    expect(text).toMatchObject({ base: "main", base_remote: "upstream" });
  });

  it("keeps the request on the push repository when the forge confirms no parent", async () => {
    // An `upstream` remote naming an unrelated project: a candidate, but the
    // forge says the push repository is not a fork.
    const OTHER = { ...REPO, owner: "someone", repo: "else" };
    daemon({
      status: retarget(PUSHED_STATUS, {
        ahead_of_default: 1,
        pr_candidates: [
          {
            remote: "upstream",
            repo: OTHER as GitPushTarget["repo"] & object,
            default_branch: "main",
            ahead_of_default: 4,
          },
        ],
      }),
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Create PR" }));
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({ repo: REPO, expect: { ...PINNED, base_repo: REPO } });
  });

  it("names the fork when asking before pushing its default branch", async () => {
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    daemon({
      status: retarget(
        { ...DIRTY, branch: "main" },
        {
          branch: "main",
          repo: FORK as GitPushTarget["repo"],
          ahead_of_default: null,
          // Nothing the main project lacks, so no request is offered.
          pr_candidates: [
            {
              remote: "upstream",
              repo: REPO as GitPushTarget["repo"] & object,
              default_branch: "main",
              ahead_of_default: 0,
            },
          ],
        },
      ),
      repoInfo: {
        repo: FORK,
        default_branch: "main",
        parent: { repo: REPO, default_branch: "main" },
      },
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByText(/default branch of your fork, alice\/fork/)).toBeTruthy();
    expect(writes()).toEqual([]);
  });

  it("says that a pull request follows the push of a fork's default branch", async () => {
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    daemon({
      status: retarget(
        { ...DIRTY, branch: "main" },
        {
          branch: "main",
          repo: FORK as GitPushTarget["repo"],
          ahead_of_default: null,
          pr_candidates: [
            {
              remote: "upstream",
              repo: REPO as GitPushTarget["repo"] & object,
              default_branch: "main",
              ahead_of_default: 2,
            },
          ],
        },
      ),
      repoInfo: {
        repo: FORK,
        default_branch: "main",
        parent: { repo: REPO, default_branch: "main" },
      },
    });
    renderButton();
    fireEvent.click(
      await screen.findByRole("button", { name: "Commit, push & PR into acme/widget" }),
    );
    expect(await screen.findByText(/then opens a pull request into acme\/widget/)).toBeTruthy();
    expect(screen.queryByText(/without a pull request/)).toBeNull();
    expect(writes()).toEqual([]);
  });

  it("asks before pushing while a split remote's own default branch is unknown", async () => {
    // origin fetches acme/parent and pushes to alice/fork; the forge lookup
    // failed, so the fork's default branch is unknown and any push asks.
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    const PARENT = { ...REPO, owner: "acme", repo: "parent" };
    daemon({
      status: retarget(
        { ...DIRTY, branch: "trunk" },
        {
          branch: "trunk",
          repo: FORK as GitPushTarget["repo"],
          url: "https://github.com/alice/fork.git",
          default_branch: "main",
          counts_unknown: true,
          pr_candidates: [
            {
              remote: "origin",
              repo: PARENT as GitPushTarget["repo"] & object,
              default_branch: "main",
              ahead_of_default: 1,
            },
          ],
        },
      ),
      fail: { forge_repo_info: "the forge timed out" },
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(
      await screen.findByText(/could not confirm which branch is the default of alice\/fork/),
    ).toBeTruthy();
    expect(writes()).toEqual([]);
  });

  it("never opens the PR dialog's request in the fork after a failed forge lookup", async () => {
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    const PARENT = { ...REPO, owner: "acme", repo: "parent" };
    const status = retarget(PUSHED_STATUS, {
      repo: FORK as GitPushTarget["repo"],
      url: "https://github.com/alice/fork.git",
      pr_candidates: [
        {
          remote: "upstream",
          repo: PARENT as GitPushTarget["repo"] & object,
          default_branch: "main",
          ahead_of_default: 1,
        },
      ],
    });
    daemon({ status, fail: { forge_repo_info: "the forge timed out" } });
    render(
      <CreatePullRequestDialog summary={THREAD} status={status} open onOpenChange={() => {}} />,
    );
    expect(await screen.findByText(/the forge timed out/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Base branch"), { target: { value: "main" } });
    const open = screen.getByRole("button", { name: "Open pull request" });
    expect(open.hasAttribute("disabled")).toBe(true);
    fireEvent.click(open);
    expect(writes()).toEqual([]);
  });

  it("names the sign-in the PR dialog needs instead of looking forever", async () => {
    // A candidate remote, but no account signed in to the forge: the dialog
    // says so and Open stays off; the skeleton is only for a running lookup.
    const FORK = { ...REPO, owner: "alice", repo: "fork" };
    const PARENT = { ...REPO, owner: "acme", repo: "parent" };
    const status = retarget(PUSHED_STATUS, {
      repo: FORK as GitPushTarget["repo"],
      pr_candidates: [
        {
          remote: "upstream",
          repo: PARENT as GitPushTarget["repo"] & object,
          default_branch: "main",
          ahead_of_default: 1,
        },
      ],
    });
    daemon({ status });
    const base = request.getMockImplementation();
    request.mockImplementation(async (body: Body) =>
      body.type === "forge_list_accounts"
        ? { type: "forge_accounts", accounts: [], capabilities: [] }
        : base?.(body),
    );
    render(
      <CreatePullRequestDialog summary={THREAD} status={status} open onOpenChange={() => {}} />,
    );
    expect(await screen.findByText(/Sign in to GitHub in Settings → Forges/)).toBeTruthy();
    expect(screen.queryByText("Looking for a forge remote…")).toBeNull();
    fireEvent.change(screen.getByLabelText("Base branch"), { target: { value: "main" } });
    expect(screen.getByRole("button", { name: "Open pull request" }).hasAttribute("disabled")).toBe(
      true,
    );
    expect(writes()).toEqual([]);
  });

  it("keeps the chain's pin when the PR dialog takes over for a missing base", async () => {
    daemon({ status: retarget(COMMITTED_STATUS, { default_branch: null }) });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Push & create PR" }));
    // The push ran; the base is the person's call, so the dialog opens.
    const base = await screen.findByLabelText("Base branch");
    expect(writes()).toEqual(["git_push"]);
    fireEvent.change(base, { target: { value: "develop" } });
    fireEvent.click(screen.getByRole("button", { name: "Open pull request" }));
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({ repo: REPO, base: "develop", expect: PINNED });
    expect(request.mock.calls.some(([body]) => body.type === "forge_detect_repo")).toBe(false);
  });

  it("stops offering a chain when a status re-read fails", async () => {
    daemon({ status: COMMITTED_STATUS });
    renderButton();
    await screen.findByRole("button", { name: "Push & create PR" });
    const base = request.getMockImplementation();
    request.mockImplementation(async (body: Body) => {
      if (body.type === "git_status") throw new Error("the workspace is gone");
      return base?.(body);
    });
    fireEvent.focus(window);
    const off = await screen.findByRole("button", { name: "Commit" });
    expect(off.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(off);
    expect(writes()).toEqual([]);
  });

  it("asks before pushing the push remote's default branch, whatever the remote is called", async () => {
    daemon({
      status: retarget(
        { ...DIRTY, branch: "trunk", default_branch: null },
        { remote: "work", branch: "trunk", default_branch: "trunk", ahead_of_default: null },
      ),
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByText("Push to trunk?")).toBeTruthy();
    expect(writes()).toEqual([]);
  });

  it("names the daemon's refusal when the branch moved mid-chain", async () => {
    daemon({
      fail: {
        git_commit:
          "the workspace is now on main, not feature/widget, so nothing was committed; run the action again if main is where it should go",
      },
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Commit failed", variant: "error" }),
      ),
    );
    expect(pushToast.mock.calls.at(-1)?.[0].description).toContain("now on main");
    expect(writes()).toEqual(["generate_git_commit_message", "git_commit"]);
  });

  it("waits for the forge before offering a chain that could open a PR", async () => {
    let answer: (value: unknown) => void = () => {};
    daemon();
    const base = request.getMockImplementation();
    request.mockImplementation(async (body: Body) => {
      if (body.type === "forge_list_accounts") {
        return new Promise((resolve) => {
          answer = resolve;
        });
      }
      return base?.(body);
    });
    renderButton();
    const pending = await screen.findByRole("button", { name: "Commit, push & PR" });
    expect(pending.getAttribute("aria-disabled")).toBe("true");
    answer({
      type: "forge_accounts",
      accounts: [{ account_id: "a1", forge: "github", base_url: "https://github.com" }],
      capabilities: [],
    });
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Commit, push & PR" }).getAttribute("aria-disabled"),
      ).toBeNull(),
    );
  });

  it("asks for a message in the panel when an older daemon writes nothing", async () => {
    daemon({ message: "" });
    const { onPanelOpenChange } = renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() => expect(onPanelOpenChange).toHaveBeenCalledWith(true));
    expect(writes()).toEqual(["generate_git_commit_message"]);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("asks before pushing straight to the default branch", async () => {
    daemon({
      status: retarget(
        { ...DIRTY, branch: "main", upstream: "origin/main" },
        { branch: "main", ahead_of_default: null },
      ),
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByText("Push to main?")).toBeTruthy();
    expect(writes()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Push to main" }));
    await waitFor(() =>
      expect(writes()).toEqual(["generate_git_commit_message", "git_commit", "git_push"]),
    );
  });

  it("shows why there is nothing to do and runs nothing", async () => {
    daemon({ status: retarget(PUSHED_STATUS, { ahead_of_default: 0 }), prs: [] });
    renderButton();
    const button = await screen.findByRole("button", { name: "Commit" });
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("true"));
    fireEvent.click(button);
    expect(writes()).toEqual([]);
  });
});

describe("only what the person saw goes out", () => {
  const SEEN = "a".repeat(40);
  const LATER = "f".repeat(40);
  const ON_MAIN = retarget(
    { ...DIRTY, branch: "main", head_commit: SEEN },
    { branch: "main", remote_branch_exists: true, ahead_of_default: null },
  );

  /** The daemon with a real latest commit: a write pinned to another one is refused. */
  function pinning(status: GitThreadStatus, { hook = false } = {}) {
    daemon({ status });
    const workspace = { ...status };
    const plain = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    request.mockImplementation(async (body: Body) => {
      if (body.type === "git_status") return { type: "git_status", status: { ...workspace } };
      const pin = body.expect as { head_commit?: string; branch: string } | undefined;
      if (pin && (pin.head_commit !== workspace.head_commit || pin.branch !== workspace.branch)) {
        throw new ReinRequestError({ code: "conflict", message: "changed since", hint: null });
      }
      const answer = (await plain(body)) as { result?: { commit: string; status: unknown } };
      if (body.type === "git_commit" && answer.result) {
        workspace.head_commit = hook ? LATER : answer.result.commit;
        answer.result.status = { ...workspace };
      }
      return answer;
    });
    return workspace;
  }
  const changed = () =>
    act(async () => {
      deliverWorkspaceUpdate(client, { kind: "git_status_changed", workspace: "/work/widget" });
    });

  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    clearCommitDraft(draftOf("th_1"));
  });
  afterEach(cleanup);

  it("does not push the commit a hook added after the one the person asked for", async () => {
    pinning({ ...DIRTY, head_commit: SEEN }, { hook: true });
    const { onPanelOpenChange } = renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "Push failed" })),
    );
    expect(writes()).toEqual(["generate_git_commit_message", "git_commit", "git_push"]);
    const pins = request.mock.calls
      .map(([body]) => body as Body)
      .filter((body) => body.expect)
      .map((body) => (body.expect as { head_commit: string }).head_commit);
    // The message, the commit, and the push of that commit.
    expect(pins).toEqual([SEEN, SEEN, "abc1234def"]);
    const toast = pushToast.mock.calls.at(-1)?.[0];
    expect(toast.description).toContain("feature/widget has another latest commit now");
    expect(toast.description).toContain("Committed abc1234; it was not pushed.");
    // It offers a look, and sends nothing by itself.
    expect(toast.action.label).toBe("Look again");
    act(() => toast.action.onClick());
    expect(onPanelOpenChange).toHaveBeenCalledWith(true);
    expect(writes()).toHaveLength(3);
  });

  it("keeps the daemon's own words beside what is different now", async () => {
    const workspace = pinning({ ...DIRTY, head_commit: SEEN });
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    const message = "The earlier staging was kept. Look at it with: git ls-files --stage";
    request.mockImplementation(async (body: Body) => {
      if (body.type !== "git_commit") return answer(body);
      workspace.head_commit = LATER;
      throw new ReinRequestError({ code: "conflict", message, hint: null });
    });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "Commit failed" })),
    );
    const { description } = pushToast.mock.calls.at(-1)?.[0] ?? {};
    expect(description).toContain(message);
    expect(description).toContain("feature/widget has another latest commit now");
  });

  it("never lets an open question go on with a commit that came in behind it", async () => {
    const workspace = pinning(ON_MAIN);
    const { onPanelOpenChange } = renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    const go = (await screen.findByRole("button", { name: "Push to main" })) as HTMLButtonElement;
    expect(go.disabled).toBe(false);

    workspace.head_commit = LATER;
    await changed();
    await screen.findByText(/another latest commit now than the one shown here/);
    fireEvent.click(go);
    expect(writes()).toEqual([]);
    expect(go.disabled || go.getAttribute("aria-disabled") === "true").toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Look again" }));
    expect(onPanelOpenChange).toHaveBeenCalledWith(true);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Push to main" })).toBeNull());
    expect(writes()).toEqual([]);
  });

  it("leaves an open question alone while only files change", async () => {
    const workspace = pinning(ON_MAIN);
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    await screen.findByText("Push to main?");
    workspace.unstaged = { count: 2, paths: ["a", "b"], truncated: false };
    await changed();
    fireEvent.click(screen.getByRole("button", { name: "Push to main" }));
    await waitFor(() => expect(writes()).toContain("git_push"));
  });

  it("makes a new branch's chain start at the commit the question was about", async () => {
    const workspace = pinning({ ...ON_MAIN, suggested_branch: "rein/widget" });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    const make = await screen.findByRole("button", { name: "Create branch & open PR" });
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    request.mockImplementation(async (body: Body) => {
      const reply = await answer(body);
      if (body.type !== "git_create_branch") return reply;
      // Somebody commits while the branch is made; its status says so.
      Object.assign(workspace, { branch: "rein/widget", head_commit: LATER });
      return { type: "git_status", status: { ...workspace } };
    });
    fireEvent.click(make);
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "Commit failed" })),
    );
    const generate = request.mock.calls.find(
      ([body]) => body.type === "generate_git_commit_message",
    )?.[0];
    expect(generate?.expect).toMatchObject({ branch: "rein/widget", head_commit: SEEN });
    // It is refused already: nothing is described to a model, committed or pushed.
    expect(writes()).not.toContain("git_commit");
    expect(writes()).not.toContain("git_push");
  });

  describe("files left out in the panel", () => {
    const leaveOut = (branch: string) =>
      editCommitDraft(draftOf("th_1"), {
        excluded: ["src/new.ts"],
        excludedOn: { workspace: "/work/widget", branch },
      });
    const file = () => screen.findByRole<HTMLInputElement>("checkbox", { name: /src\/new\.ts/ });

    it.each([true, false])("stay out through the button (include unstaged: %s)", async (all) => {
      const staged = { count: 2, paths: ["src/widget.ts", "src/new.ts"], truncated: false };
      const status = all ? DIRTY : { ...DIRTY, staged, untracked: EMPTY };
      pinning({ ...status, head_commit: SEEN, staged_renames: [] });
      leaveOut("feature/widget");
      render(<WithPanel />);
      fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
      expect((await file()).checked).toBe(false);
      expect(screen.getByText(/this button takes them all/)).toBeTruthy();
      expect(writes()).toEqual([]);
      if (!all) {
        fireEvent.click(screen.getByLabelText("Include unstaged changes"));
        expect(screen.getByText(/1 chosen file is partly staged/)).toBeTruthy();
      }

      fireEvent.change(screen.getByLabelText("Commit message"), { target: { value: "Mine" } });
      const primary = within(screen.getByRole("dialog")).getByRole<HTMLButtonElement>("button", {
        name: "Commit, push & PR",
      });
      await waitFor(() => expect(primary.disabled).toBe(false));
      fireEvent.click(primary);
      await waitFor(() => expect(writes()).toContain("git_commit"));
      const commit = request.mock.calls.find(([body]) => body.type === "git_commit")?.[0];
      expect(commit).toMatchObject({ message: "Mine", paths: ["src/widget.ts"] });
      if (!all) expect(commit).toMatchObject({ include_unstaged: false, whole: ["src/widget.ts"] });
    });

    it("are not taken when they come back after the question was answered", async () => {
      // Taken back for now, so the question is asked without it.
      const status = { ...ON_MAIN, head_commit: SEEN, staged_renames: [] };
      pinning(status);
      editCommitDraft(draftOf("th_1"), {
        excluded: ["private.env"],
        excludedOn: { workspace: "/work/widget", branch: "main" },
      });
      render(<WithPanel />);
      fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
      fireEvent.click(await screen.findByRole("button", { name: "Push to main" }));
      // The panel names the files instead of taking whatever is there.
      expect(await screen.findByText(/this button takes them all/)).toBeTruthy();
      expect(request.mock.calls.map(([body]) => body.type)).not.toContain(
        "generate_git_commit_message",
      );
      expect(writes()).toEqual([]);
    });

    it("are not taken either on a branch that was switched to outside rein", async () => {
      pinning({ ...DIRTY, head_commit: SEEN, staged_renames: [] });
      leaveOut("somewhere/else");
      render(<WithPanel />);
      fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
      await screen.findByText(/in the commit again on this one: src\/new\.ts/);
      expect((await file()).checked).toBe(true);
      expect(writes()).toEqual([]);
    });

    it("go along to the branch rein makes for the same work", async () => {
      pinning({ ...ON_MAIN, suggested_branch: "rein/widget", staged_renames: [] });
      const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
      let status: GitThreadStatus | null = null;
      request.mockImplementation(async (body: Body) => {
        if (body.type === "git_status" && status) return { type: "git_status", status };
        const reply = (await answer(body)) as { status: GitThreadStatus };
        if (body.type === "git_create_branch") {
          status = { ...reply.status, head_commit: SEEN, staged_renames: [] };
        }
        return reply;
      });
      leaveOut("main");
      render(<WithPanel />);
      fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
      fireEvent.click(await screen.findByRole("button", { name: "Create branch & open PR" }));
      expect((await file()).checked).toBe(false);
      expect(screen.getByRole("heading", { name: "rein/widget" })).toBeTruthy();
      expect(writes()).toEqual(["git_create_branch"]);
    });
  });

  it("keeps a message from the panel that the button's own commit did not use", async () => {
    pinning({ ...DIRTY, head_commit: SEEN });
    editCommitDraft(draftOf("th_1"), { message: "Not sent yet" });
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Opened acme/widget#12." }),
      ),
    );
    const commit = request.mock.calls.find(([body]) => body.type === "git_commit")?.[0];
    expect(commit.message).toBe("Add the widget");
    expect(sentCommitDraft(draftOf("th_1")).draft?.message).toBe("Not sent yet");
  });

  describe("a pull from another address than the one pushed to", () => {
    const FROM = "https://mirror.example.com/widget.git";
    const behind = (fetch_url?: string) =>
      retarget(
        { ...PUSHED_STATUS, can_pull: true },
        { ahead_of_default: 0, behind: 2, ...(fetch_url ? { fetch_url } : {}) },
      );
    const pulls = () =>
      request.mock.calls.flatMap(([body]) => (body.type === "git_pull" ? [body.expect] : []));

    it("names the address it was decided from", async () => {
      daemon({ status: behind(FROM) });
      renderButton();
      fireEvent.click(await screen.findByRole("button", { name: "Pull" }));
      await waitFor(() => expect(pulls()).toHaveLength(1));
      expect(pulls()[0]).toMatchObject({ push_url: URL, fetch_url: FROM });
    });

    it.each([
      ["another address", FROM, `Fetches from ${FROM}`],
      ["the push address", undefined, null],
    ])("says before the press that it is from %s", async (_what, from, words) => {
      daemon({ status: behind(from) });
      renderButton();
      await screen.findByRole("button", { name: "Pull" });
      fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
      const item = await screen.findByRole("menuitem", { name: /^Pull/ });
      if (words) expect(item.textContent).toContain(words);
      else expect(item.textContent).toBe("Pull");
    });

    it.each([
      ["moved", FROM, "https://other.example.com/widget.git"],
      ["is another one than the push address now", undefined, FROM],
      ["is the push address again", FROM, undefined],
    ])("says from where it would be when that %s", async (_what, before, after) => {
      let now = behind(before);
      daemon({ status: now });
      const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
      request.mockImplementation(async (body: Body) => {
        if (body.type === "git_status") return { type: "git_status", status: now };
        if (body.type !== "git_pull") return answer(body);
        now = behind(after);
        throw new ReinRequestError({ code: "conflict", message: "Changed.", hint: null });
      });
      renderButton();
      fireEvent.click(await screen.findByRole("button", { name: "Pull" }));
      await waitFor(() =>
        expect(pushToast).toHaveBeenCalledWith(
          expect.objectContaining({
            description: expect.stringContaining(`would now fetch from ${after ?? URL}`),
          }),
        ),
      );
    });
  });

  it("goes no further on a new branch that pushes to another place than the one asked about", async () => {
    // main has a remote of its own (branch.main.pushRemote); a new branch falls back to origin.
    const status = retarget(
      { ...ON_MAIN, suggested_branch: "rein/widget" },
      { remote: "private", url: "git@internal:acme/widget.git" },
    );
    pinning(status);
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    request.mockImplementation(async (body: Body) =>
      body.type === "git_create_branch"
        ? {
            type: "git_status",
            status: retarget(
              { ...status, branch: String(body.name) },
              { remote: "origin", url: URL },
            ),
          }
        : answer(body),
    );
    renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    // Where it goes stood there before the press.
    expect(await screen.findByText(/private \(git@internal:acme\/widget\.git\)/)).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Create branch & open PR" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "The new branch pushes somewhere else" }),
      ),
    );
    const toast = pushToast.mock.calls.at(-1)?.[0];
    expect(toast.description).toContain(`origin (${URL})`);
    expect(toast.action.label).toBe("Look again");
    expect(writes()).toEqual(["git_create_branch"]);
  });

  it("does nothing when another commit arrives while the button is held down", async () => {
    const workspace = pinning({ ...DIRTY, head_commit: SEEN });
    renderButton();
    const button = await screen.findByRole("button", { name: "Commit, push & PR" });
    fireEvent.pointerDown(button);
    workspace.head_commit = LATER;
    await changed();
    fireEvent.click(button, { detail: 1 });
    expect(writes()).toEqual([]);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("nothing was done") }),
    );
    // The next press is about the commit that is there now.
    fireEvent.pointerDown(button);
    fireEvent.click(button, { detail: 1 });
    await waitFor(() => expect(writes()).toContain("git_commit"));
    const commit = request.mock.calls.find(([body]) => body.type === "git_commit")?.[0];
    expect(commit.expect.head_commit).toBe(LATER);
  });

  it("commits no file that appeared while the button was held down", async () => {
    const workspace = pinning({ ...DIRTY, head_commit: SEEN });
    renderButton();
    const button = await screen.findByRole("button", { name: "Commit, push & PR" });
    fireEvent.pointerDown(button);
    // The same action, commit and place: only one file more.
    workspace.untracked = { count: 2, paths: ["src/new.ts", "secrets.txt"], truncated: false };
    await changed();
    fireEvent.click(button, { detail: 1 });
    expect(writes()).toEqual([]);
    expect(pushToast).toHaveBeenCalledTimes(1);
  });

  it("reads at once when the daemon says something changed, and drops the read before it", async () => {
    pinning({ ...DIRTY, head_commit: SEEN });
    renderButton();
    await screen.findByRole("button", { name: "Commit, push & PR" });
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    const reads: ((status: GitThreadStatus) => void)[] = [];
    request.mockImplementation((body: Body) =>
      body.type === "git_status"
        ? new Promise((resolve) => {
            reads.push((status) => resolve({ type: "git_status", status }));
          })
        : answer(body),
    );
    await changed();
    await changed();
    expect(reads).toHaveLength(2);
    await act(async () => reads[1]?.({ ...PUSHED_STATUS, head_commit: LATER }));
    await screen.findByRole("button", { name: "Create PR" });
    await act(async () => reads[0]?.({ ...DIRTY, head_commit: SEEN }));
    expect(screen.getByRole("button", { name: "Create PR" })).toBeTruthy();
  });

  it("says a push worked when its status could not be read, and offers nothing from the old one", async () => {
    daemon({ status: COMMITTED_STATUS, prs: [] });
    const plain = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    let readable = true;
    request.mockImplementation(async (body: Body) => {
      if (body.type === "git_status" && !readable) throw new Error("git timed out");
      const answer = (await plain(body)) as { result?: Record<string, unknown> };
      if (body.type === "git_push" && answer.result) {
        readable = false;
        answer.result.status_unavailable = true;
        answer.result.status = { ...PUSHED_STATUS, unstaged: EMPTY };
      }
      return answer;
    });
    // No pull request, so the chain ends with the push.
    renderButton();
    await screen.findByRole("button", { name: "Push & create PR" });
    fireEvent.click(screen.getByRole("button", { name: "Git action options" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /^Push/ }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Pushed feature/widget to origin/feature/widget.",
          description: expect.stringContaining("could not be read yet"),
          variant: "success",
        }),
      ),
    );
    expect(pushToast.mock.calls.every(([toast]) => toast.variant !== "error")).toBe(true);
    // The same words, off, and no second push.
    const button = await screen.findByRole("button", { name: "Push & create PR" });
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("true"));
    fireEvent.click(button);
    expect(writes()).toEqual(["git_push"]);

    readable = true;
    fireEvent.focus(window);
    const next = await screen.findByRole("button", { name: "Create PR" });
    expect(next.getAttribute("aria-disabled")).toBeNull();
  });
});

/** The header's button for one thread, as the pane reuses it for the next. */
function Header({ summary }: { summary: ThreadSummary }) {
  const [open, setOpen] = useState(false);
  return <GitActions summary={summary} showButton panelOpen={open} onPanelOpenChange={setOpen} />;
}

describe("a thread left while git works or asks (ADR-260)", () => {
  const OTHER = { ...THREAD, thread_id: "th_2", title: "Another" } as ThreadSummary;
  const ON_MAIN: GitThreadStatus = retarget(
    { ...DIRTY, branch: "main", suggested_branch: "rein/widget" },
    { branch: "main" },
  );
  const threadsWrittenTo = () =>
    request.mock.calls
      .map(([body]) => body as Body)
      .filter((body) => writes().includes(body.type))
      .map((body) => body.thread_id);
  /** Holds the daemon's answer to one kind of request. */
  function hold(type: string) {
    const answer = request.getMockImplementation() as (body: Body) => Promise<unknown>;
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    request.mockImplementation(async (body: Body) => {
      if (body.type === type) await gate;
      return answer(body);
    });
    return () => act(async () => release());
  }

  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    openThread.mockReset();
    front.focus = null;
    front.asked = [];
    clearCommitDraft(draftOf("th_1"));
    clearCommitDraft(draftOf("th_2"));
  });
  afterEach(() => {
    cleanup();
    front.focus = null;
  });

  it("drops the push question when another thread is shown", async () => {
    daemon({ status: ON_MAIN });
    const view = render(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(await screen.findByText("Push to main?")).toBeTruthy();
    view.rerender(<Header summary={OTHER} />);
    await waitFor(() => expect(screen.queryByText("Push to main?")).toBeNull());
    expect(writes()).toEqual([]);
    view.rerender(<Header summary={THREAD} />);
    await screen.findByRole("button", { name: "Commit & push" });
    expect(screen.queryByText("Push to main?")).toBeNull();
  });

  it("keeps a chain on its thread, and allows no second one on the way back", async () => {
    daemon();
    const release = hold("git_commit");
    const view = render(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await screen.findByText("Committing…");

    view.rerender(<Header summary={OTHER} />);
    // The next thread is not busy with it.
    await screen.findByRole("button", { name: "Commit, push & PR" });
    view.rerender(<Header summary={THREAD} />);
    expect(screen.getByText("Committing…")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Commit, push & PR" })).toBeNull();

    await release();
    await waitFor(() => expect(screen.queryByText("Committing…")).toBeNull());
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Opened acme/widget#12." }),
      ),
    );
    expect(writes().filter((type) => type === "git_commit")).toHaveLength(1);
    expect(new Set(threadsWrittenTo())).toEqual(new Set(["th_1"]));
  });

  it("stays one button, as wide as its longest words, through a chain", async () => {
    daemon();
    const release = hold("git_commit");
    render(<Header summary={THREAD} />);
    const button = await screen.findByRole("button", { name: "Commit, push & PR" });
    const words = () => {
      const all = [...button.querySelectorAll<HTMLElement>(".q-swap-i")];
      return all.map((node) => node.dataset.text ?? node.textContent).sort();
    };
    const resting = words();
    expect(resting).toEqual(expect.arrayContaining(["View PR", "Creating branch…"]));
    button.focus();
    fireEvent.click(button);
    await screen.findByText("Committing…");
    // The same element with the same words: no jump, and the focus stays.
    expect(document.activeElement).toBe(button);
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(words()).toEqual(resting);
    await release();
  });

  it("asks for the message on its own thread, not on the one shown by then", async () => {
    daemon({ message: "" });
    const release = hold("generate_git_commit_message");
    const view = render(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await screen.findByText("Writing message…");
    view.rerender(<Header summary={OTHER} />);
    await release();

    await waitFor(() => expect(pushToast).toHaveBeenCalledTimes(1));
    const toast = pushToast.mock.calls[0]?.[0];
    expect(toast.title).toBe("“Add the widget” needs a commit message to go on.");
    expect(screen.queryByLabelText("Commit message")).toBeNull();
    toast.action.onClick();
    expect(openThread).toHaveBeenCalledWith("th_1");

    view.rerender(<Header summary={THREAD} />);
    fireEvent.change(await screen.findByLabelText("Commit message"), {
      target: { value: "My words" },
    });
    const dialog = screen.getByRole("dialog");
    fireEvent.click(await within(dialog).findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    expect(new Set(threadsWrittenTo())).toEqual(new Set(["th_1"]));
  });

  it("goes on at the thread's computer when another comes to the front", async () => {
    daemon();
    front.focus = "machine:a";
    const release = hold("git_commit");
    const view = render(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await screen.findByText("Committing…");
    view.unmount();
    front.focus = "machine:b";
    await release();
    await waitFor(() => expect(writes()).toContain("forge_open_pr"));
    expect(new Set(front.asked)).toEqual(new Set(["machine:a"]));
  });

  it("does not fetch for, or show, a thread that was left while its status was read", async () => {
    daemon({ status: { ...DIRTY, can_pull: true } });
    const view = render(<Header summary={THREAD} />);
    await screen.findByRole("button", { name: "Commit, push & PR" });
    const release = hold("git_status");
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    view.rerender(<Header summary={OTHER} />);
    await release();
    await screen.findByRole("button", { name: "Commit, push & PR" });
    expect(
      request.mock.calls.filter(([body]) => body.type === "git_fetch" && body.thread_id === "th_1"),
    ).toEqual([]);
  });

  it("keeps a typed branch name while another thread is shown", async () => {
    daemon({ status: ON_MAIN });
    const view = render(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    fireEvent.change(await screen.findByLabelText("New branch"), {
      target: { value: "my/branch" },
    });
    view.rerender(<Header summary={OTHER} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(((await screen.findByLabelText("New branch")) as HTMLInputElement).value).toBe(
      "rein/widget",
    );
    view.rerender(<Header summary={THREAD} />);
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(((await screen.findByLabelText("New branch")) as HTMLInputElement).value).toBe(
      "my/branch",
    );
    // Cancel gives it up.
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
    expect(((await screen.findByLabelText("New branch")) as HTMLInputElement).value).toBe(
      "rein/widget",
    );
  });
});
