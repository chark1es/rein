// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { GitThreadStatus, ThreadSummary } from "@/gen";

const request = vi.hoisted(() => vi.fn());
const pushToast = vi.hoisted(() => vi.fn());
const openExternalUrl = vi.hoisted(() => vi.fn(async () => {}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  pushToast,
  onAppEvent: () => () => {},
  navigate: vi.fn(),
}));
vi.mock("@/lib/platform/openExternal", () => ({ openExternalUrl }));

import { GitActions } from "./GitActions";

const EMPTY = { count: 0, paths: [], truncated: false };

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
  ahead_of_default: 0,
  push_remote: "origin",
};

const COMMITTED_STATUS: GitThreadStatus = {
  ...DIRTY,
  unstaged: EMPTY,
  untracked: EMPTY,
  ahead_of_default: 1,
};

const PUSHED_STATUS: GitThreadStatus = { ...COMMITTED_STATUS, upstream: "origin/feature/widget" };

const REPO = { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" };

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

type Body = { type: string; [key: string]: unknown };

/** A fake daemon: a git workspace and a GitHub account, scripted per test. */
function daemon({
  status = DIRTY,
  prs = [] as unknown[],
  message = "Add the widget",
  prText = { title: "Add the widget", body: "It helps." },
  fail = {} as Partial<Record<string, string>>,
}: {
  status?: GitThreadStatus;
  prs?: unknown[];
  message?: string;
  prText?: { title: string; body: string };
  fail?: Partial<Record<string, string>>;
} = {}) {
  let current = status;
  request.mockImplementation(async (body: Body) => {
    const failure = fail[body.type];
    if (failure) throw new Error(failure);
    switch (body.type) {
      case "git_status":
        return { type: "git_status", status: current };
      case "forge_detect_repo":
        return {
          type: "forge_repos",
          repos: [{ remote: "origin", repo: REPO, url: "https://github.com/acme/widget.git" }],
        };
      case "forge_list_accounts":
        return {
          type: "forge_accounts",
          accounts: [{ account_id: "a1", forge: "github", base_url: "https://github.com" }],
          capabilities: [],
        };
      case "forge_list_prs":
        return { type: "forge_prs", prs, page: 1, has_more: false };
      case "generate_git_commit_message":
        return { type: "generated_commit_message", message };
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
    "forge_detect_repo",
    "forge_list_accounts",
    "forge_list_prs",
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

describe("GitActions button", () => {
  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    openExternalUrl.mockClear();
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
    const commit = request.mock.calls.find(([body]) => body.type === "git_commit")?.[0];
    expect(commit).toMatchObject({ message: "Add the widget", include_unstaged: true });
    const push = request.mock.calls.find(([body]) => body.type === "git_push")?.[0];
    expect(push).toMatchObject({ set_upstream: true });
    const open = request.mock.calls.find(([body]) => body.type === "forge_open_pr")?.[0];
    expect(open).toMatchObject({
      title: "Add the widget",
      body: "It helps.",
      base: "main",
      repo: REPO,
      draft: false,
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

  it("asks for a message in the panel when generation writes nothing", async () => {
    daemon({ message: "" });
    const { onPanelOpenChange } = renderButton();
    fireEvent.click(await screen.findByRole("button", { name: "Commit, push & PR" }));
    await waitFor(() => expect(onPanelOpenChange).toHaveBeenCalledWith(true));
    expect(writes()).toEqual(["generate_git_commit_message"]);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("asks before pushing straight to the default branch", async () => {
    daemon({
      status: {
        ...DIRTY,
        branch: "main",
        upstream: "origin/main",
        ahead_of_default: null,
      },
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
    daemon({ status: { ...PUSHED_STATUS, ahead_of_default: 0 }, prs: [] });
    renderButton();
    const button = await screen.findByRole("button", { name: "Commit" });
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("true"));
    fireEvent.click(button);
    expect(writes()).toEqual([]);
  });
});
