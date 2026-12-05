import { describe, expect, it, vi } from "vitest";

import type {
  ForgePrSummary,
  ForgePullRequest,
  ForgeRepoRef,
  GitCommitResult,
  GitPushResult,
  GitThreadStatus,
} from "@/gen";

import { type ChainDeps, type ChainPhase, NO_MESSAGE, runGitChain } from "./chain";

const EMPTY = { count: 0, paths: [], truncated: false };

const STATUS: GitThreadStatus = {
  branch: "feature/widget",
  upstream: null,
  ahead: 0,
  behind: 0,
  staged: EMPTY,
  unstaged: { count: 1, paths: ["a.ts"], truncated: false },
  untracked: EMPTY,
  operation: null,
  default_branch: "main",
  ahead_of_default: 0,
  push_remote: "origin",
  remote_count: 1,
};

const REPO: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const PINNED = { branch: "feature/widget", push_remote: "origin" };

const COMMITTED: GitCommitResult = {
  commit: "abc1234def",
  short_commit: "abc1234",
  subject: "Add the widget",
  status: { ...STATUS, unstaged: EMPTY, ahead_of_default: 1 },
};

const PUSHED: GitPushResult = {
  branch: "feature/widget",
  upstream: "origin/feature/widget",
  status: { ...COMMITTED.status, upstream: "origin/feature/widget" },
};

const OPENED = {
  summary: { number: 12, web_url: "https://github.com/acme/widget/pull/12" },
} as unknown as ForgePullRequest;

const EXISTING = {
  number: 9,
  web_url: "https://github.com/acme/widget/pull/9",
} as unknown as ForgePrSummary;

/** Fake daemon calls that record what each was asked, thread id left out. */
function deps(overrides: Partial<ChainDeps> = {}): ChainDeps & { calls: string[] } {
  const calls: string[] = [];
  const record =
    <T>(name: string, value: T, skipFirst = true) =>
    async (...args: unknown[]) => {
      const shown = (skipFirst ? args.slice(1) : args).map((arg) =>
        typeof arg === "object" && arg !== null ? JSON.stringify(arg) : String(arg),
      );
      calls.push(`${name}(${shown.join(",")})`);
      return value;
    };
  return {
    calls,
    generateCommitMessage: record("generateCommitMessage", {
      message: "Add the widget",
      fallback: false,
    }),
    commit: record("commit", COMMITTED),
    push: record("push", PUSHED),
    generatePullRequest: record("generatePullRequest", {
      title: "Add the widget",
      body: "It helps.",
    }),
    findOpenPr: async (repo: ForgeRepoRef, branch: string) => {
      calls.push(`findOpenPr(${repo.repo},${branch})`);
      return null;
    },
    openPr: record("openPr", OPENED),
    ...overrides,
  };
}

const pinned = JSON.stringify(PINNED);

describe("runGitChain", () => {
  it("runs commit, push and PR in order, every write pinned to the branch and remote", async () => {
    const api = deps();
    const phases: ChainPhase[] = [];
    const outcome = await runGitChain(
      api,
      { threadId: "th_1", action: "commit_push_pr", status: STATUS, repo: REPO },
      (phase) => phases.push(phase),
    );
    expect(outcome.kind).toBe("done");
    expect(outcome.done).toEqual({ commit: COMMITTED, push: PUSHED, pr: OPENED });
    expect(api.calls).toEqual([
      "generateCommitMessage(true)",
      `commit(Add the widget,true,${pinned})`,
      `push(true,${pinned})`,
      "findOpenPr(widget,feature/widget)",
      "generatePullRequest(main)",
      `openPr(${JSON.stringify(REPO)},Add the widget,It helps.,main,${pinned})`,
    ]);
    expect(phases).toEqual([
      "generating_message",
      "committing",
      "pushing",
      "checking_pr",
      "generating_pr",
      "opening_pr",
    ]);
  });

  it("views a request opened since the button last asked instead of opening another", async () => {
    const openPr = vi.fn();
    const api = deps({ findOpenPr: async () => EXISTING, openPr });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "push_pr",
      status: { ...STATUS, unstaged: EMPTY, ahead_of_default: 1 },
      repo: REPO,
    });
    expect(outcome).toEqual({ kind: "done", done: { push: PUSHED, existingPr: EXISTING } });
    expect(openPr).not.toHaveBeenCalled();
    expect(api.calls.some((call) => call.startsWith("generatePullRequest"))).toBe(false);
  });

  it("notes plain words when no model could write them", async () => {
    const api = deps({
      generateCommitMessage: async () => ({ message: "Update a.ts", fallback: true }),
      generatePullRequest: async () => ({ title: "Update a.ts", body: "", fallback: true }),
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push_pr",
      status: STATUS,
      repo: REPO,
    });
    expect(outcome.kind).toBe("done");
    expect(outcome.done.plainText).toEqual({ message: true, pr: true });
  });

  it("uses a written message and generates nothing for it", async () => {
    const generateCommitMessage = vi.fn();
    const api = deps({ generateCommitMessage });
    await runGitChain(api, {
      threadId: "th_1",
      action: "commit",
      status: STATUS,
      repo: null,
      message: "  Mine  ",
      includeUnstaged: false,
    });
    expect(generateCommitMessage).not.toHaveBeenCalled();
    expect(api.calls).toEqual([`commit(Mine,false,${pinned})`]);
  });

  it("stops at the push and keeps the commit it made", async () => {
    const api = deps({
      push: async () => {
        throw new Error("the remote has commits this branch does not; pull or rebase");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push_pr",
      status: STATUS,
      repo: REPO,
    });
    expect(outcome).toEqual({
      kind: "failed",
      step: "push",
      error: "the remote has commits this branch does not; pull or rebase",
      done: { commit: COMMITTED },
    });
    expect(api.calls.some((call) => call.startsWith("openPr"))).toBe(false);
  });

  it("reports the daemon refusing a moved branch as the commit step, with nothing done", async () => {
    const api = deps({
      commit: async () => {
        throw new Error(
          "the workspace is now on main, not feature/widget, so nothing was committed",
        );
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push_pr",
      status: STATUS,
      repo: REPO,
    });
    expect(outcome).toMatchObject({ kind: "failed", step: "commit", done: {} });
    expect(api.calls.some((call) => call.startsWith("push"))).toBe(false);
  });

  it("reports a failed generation as the commit step, before anything ran", async () => {
    const api = deps({
      generateCommitMessage: async () => {
        throw new Error("claude exited with status 1");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push",
      status: STATUS,
      repo: null,
    });
    expect(outcome).toMatchObject({ kind: "failed", step: "commit", done: {} });
    expect(api.calls).toEqual([]);
  });

  it("hands over for a message when an older daemon writes nothing", async () => {
    const api = deps({ generateCommitMessage: async () => ({ message: "", fallback: false }) });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push_pr",
      status: STATUS,
      repo: REPO,
    });
    expect(outcome).toEqual({ kind: "needs_message", done: {} });
    expect(api.calls).toEqual([]);
  });

  it("hands over to the PR dialog after pushing when no PR text comes back", async () => {
    const api = deps({ generatePullRequest: async () => ({ title: "", body: "" }) });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "push_pr",
      status: { ...STATUS, unstaged: EMPTY, ahead_of_default: 1 },
      repo: REPO,
    });
    expect(outcome).toMatchObject({ kind: "needs_pr_details", done: { push: PUSHED } });
    expect(api.calls.some((call) => call.startsWith("openPr"))).toBe(false);
  });

  it("never guesses a base: no default branch hands over to the PR dialog", async () => {
    const generatePullRequest = vi.fn();
    const api = deps({ generatePullRequest });
    const noDefault = { ...STATUS, unstaged: EMPTY, default_branch: null };
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "pr",
      status: noDefault,
      repo: REPO,
    });
    expect(outcome.kind).toBe("needs_pr_details");
    expect(generatePullRequest).not.toHaveBeenCalled();
  });

  it("stops at the forge and keeps the commit and the push", async () => {
    const api = deps({
      openPr: async () => {
        throw new Error("rate limited; try again in 40s");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit_push_pr",
      status: STATUS,
      repo: REPO,
    });
    expect(outcome).toEqual({
      kind: "failed",
      step: "pr",
      error: "rate limited; try again in 40s",
      done: { commit: COMMITTED, push: PUSHED },
    });
  });

  it("keeps an empty error as the no-message marker", async () => {
    const api = deps({
      commit: async () => {
        throw new Error("");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "commit",
      status: STATUS,
      repo: null,
      message: "x",
    });
    expect(outcome).toMatchObject({ kind: "failed", error: NO_MESSAGE });
  });
});
