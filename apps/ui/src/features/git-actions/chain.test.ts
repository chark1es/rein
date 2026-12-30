import { describe, expect, it, vi } from "vitest";

import type {
  ForgePrSummary,
  ForgePullRequest,
  ForgeRepoRef,
  GitCommitResult,
  GitPushResult,
  GitThreadStatus,
} from "@/gen";

import { clientProto, ReinRequestError } from "@/lib/client/errors";

import { type ChainDeps, type ChainPhase, NO_MESSAGE, runGitChain, unconfirmedPush } from "./chain";
import type { ForgeContext } from "./logic";

const EMPTY = { count: 0, paths: [], truncated: false };

const REPO: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const URL = "https://github.com/acme/widget.git";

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
  remote_count: 1,
  push_target: {
    remote: "origin",
    url: URL,
    repo: REPO,
    branch: "feature/widget",
    remote_branch_exists: false,
    ahead: 0,
    behind: 0,
    default_branch: "main",
    ahead_of_default: 0,
  },
};

/** STATUS with its push target changed. */
function withTarget(overrides: Partial<NonNullable<GitThreadStatus["push_target"]>>) {
  const target = STATUS.push_target;
  if (!target) throw new Error("STATUS has a push target");
  return { ...STATUS, push_target: { ...target, ...overrides } };
}

const PINNED = { branch: "feature/widget", push_remote: "origin", push_url: URL };

const COMMITTED: GitCommitResult = {
  commit: "abc1234def",
  short_commit: "abc1234",
  subject: "Add the widget",
  status: { ...STATUS, unstaged: EMPTY },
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
    findOpenPr: async (repo: ForgeRepoRef, branch: string, headOwner: string | null) => {
      calls.push(
        `findOpenPr(${repo.owner}/${repo.repo},${headOwner ? `${headOwner}:` : ""}${branch})`,
      );
      return null;
    },
    openPr: record("openPr", OPENED),
    ...overrides,
  };
}

const pinned = JSON.stringify(PINNED);
/** The pull request step's pin: the chain's, plus the repository it opens on. */
const prPinned = JSON.stringify({ ...PINNED, base_repo: REPO });

/** A fork: origin pushes to alice/fork, and the main project is acme/widget. */
const FORK: ForgeRepoRef = { ...REPO, owner: "alice", repo: "fork" };
const FORK_URL = "https://github.com/alice/fork.git";
const FORK_STATUS = withTarget({
  url: FORK_URL,
  repo: FORK,
  ahead_of_default: 1,
  pr_candidates: [{ remote: "upstream", repo: REPO, default_branch: "trunk", ahead_of_default: 2 }],
});

/** The forge confirmed acme/widget as alice/fork's parent. */
const CONFIRMED: ForgeContext = {
  kind: "ready",
  repo: REPO,
  openPr: null,
  base: { repo: REPO, branch: "trunk", remote: "upstream", headOwner: "alice" },
  pushDefault: "main",
};

describe("runGitChain", () => {
  it("opens on the push repository when the forge confirmed no parent", async () => {
    // Candidates alone never route a request: no confirmation, same repository.
    const api = deps();
    await runGitChain(api, { threadId: "th_1", action: "pr", status: FORK_STATUS });
    expect(api.calls).toContain("findOpenPr(alice/fork,feature/widget)");
    expect(api.calls.at(-1)).toContain(`openPr(${JSON.stringify(FORK)}`);
  });

  it("opens a fork's request on the main project's default branch, head and pin included", async () => {
    const api = deps();
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "push_pr",
      status: FORK_STATUS,
      forge: CONFIRMED,
    });
    expect(outcome.kind).toBe("done");
    const forkPin = { branch: "feature/widget", push_remote: "origin", push_url: FORK_URL };
    expect(api.calls).toEqual([
      // The push goes to the fork, pinned to its remote and URL.
      `push(true,${JSON.stringify(forkPin)})`,
      // The text is written against the main project's default branch.
      `generatePullRequest(trunk,upstream,${JSON.stringify(forkPin)})`,
      // The open request is looked up on the main project by the fork's head.
      "findOpenPr(acme/widget,alice:feature/widget)",
      `openPr(${JSON.stringify(REPO)},Add the widget,It helps.,trunk,${JSON.stringify({ ...forkPin, base_repo: REPO })})`,
    ]);
  });

  it("looks for the fork's request on the main project again when the open is refused", async () => {
    const lookups: string[] = [];
    const api = deps({
      findOpenPr: async (repo, branch, headOwner) => {
        lookups.push(`${repo.owner}/${repo.repo} ${headOwner}:${branch}`);
        return lookups.length === 1 ? null : EXISTING;
      },
      openPr: async () => {
        throw new Error("A pull request already exists for alice:feature/widget.");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "pr",
      status: FORK_STATUS,
      forge: CONFIRMED,
    });
    expect(outcome).toEqual({ kind: "done", done: { existingPr: EXISTING } });
    expect(lookups).toEqual([
      "acme/widget alice:feature/widget",
      "acme/widget alice:feature/widget",
    ]);
  });

  it("hands a fork whose main project names no default branch to the dialog", async () => {
    const api = deps();
    const forge: ForgeContext = {
      ...CONFIRMED,
      base: {
        repo: REPO,
        branch: null,
        remote: "upstream",
        headOwner: "alice",
      },
    };
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "pr",
      status: FORK_STATUS,
      forge,
    });
    expect(outcome.kind).toBe("needs_pr_details");
    expect(api.calls).toEqual([]);
  });

  it("runs commit, push and PR in order, every write pinned to the branch and remote", async () => {
    const api = deps();
    const phases: ChainPhase[] = [];
    const outcome = await runGitChain(
      api,
      { threadId: "th_1", action: "commit_push_pr", status: STATUS },
      (phase) => phases.push(phase),
    );
    expect(outcome.kind).toBe("done");
    expect(outcome.done).toEqual({ commit: COMMITTED, push: PUSHED, pr: OPENED });
    expect(api.calls).toEqual([
      `generateCommitMessage(true,${pinned})`,
      `commit(Add the widget,true,${pinned})`,
      `push(true,${pinned})`,
      `generatePullRequest(main,null,${pinned})`,
      // Asked right before the open, after the slow generation.
      "findOpenPr(acme/widget,feature/widget)",
      `openPr(${JSON.stringify(REPO)},Add the widget,It helps.,main,${prPinned})`,
    ]);
    expect(phases).toEqual([
      "generating_message",
      "committing",
      "pushing",
      "generating_pr",
      "checking_pr",
      "opening_pr",
    ]);
  });

  it("views a request opened while the text was being written instead of opening another", async () => {
    const openPr = vi.fn();
    const api = deps({ findOpenPr: async () => EXISTING, openPr });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "push_pr",
      status: withTarget({ ahead_of_default: 1 }),
    });
    expect(outcome).toEqual({ kind: "done", done: { push: PUSHED, existingPr: EXISTING } });
    expect(openPr).not.toHaveBeenCalled();
  });

  it("resolves a forge's 'already exists' refusal to the request that exists", async () => {
    let lookups = 0;
    const api = deps({
      findOpenPr: async () => (++lookups === 1 ? null : EXISTING),
      openPr: async () => {
        throw new Error("A pull request already exists for acme:feature/widget.");
      },
    });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "pr",
      status: withTarget({ remote_branch_exists: true, ahead_of_default: 1 }),
    });
    expect(outcome).toEqual({ kind: "done", done: { existingPr: EXISTING } });
  });

  it("says why the open failed when what is open now is of another commit", async () => {
    const other = { ...EXISTING, head_sha: "f".repeat(40) };
    let lookups = 0;
    const api = deps({
      findOpenPr: async () => (++lookups === 1 ? null : other),
      openPr: async () => {
        throw new Error("The branch changed.");
      },
    });
    const status = {
      ...withTarget({ remote_branch_exists: true, ahead_of_default: 1 }),
      head_commit: "a".repeat(40),
    };
    const outcome = await runGitChain(api, { threadId: "th_1", action: "pr", status });
    expect(outcome).toMatchObject({ kind: "failed", step: "pr", error: "The branch changed." });
  });

  it("does not know what became of a commit without an answer, and does of one never sent", async () => {
    const commit = async (cause: Error) =>
      runGitChain(
        deps({
          commit: async () => {
            throw cause;
          },
        }),
        { threadId: "th_1", action: "commit", status: STATUS },
      );
    const lost = new ReinRequestError(clientProto("internal", "requestTimeout"));
    expect(await commit(lost)).toMatchObject({ kind: "failed", step: "commit", uncertain: true });
    const unsent = new ReinRequestError(clientProto("internal", "notConnected"));
    const refused = new ReinRequestError(clientProto("unsupported", "stagedSelectionUnsupported"));
    for (const cause of [unsent, refused, new Error("the hook timed out")]) {
      expect(await commit(cause)).not.toHaveProperty("uncertain");
    }
    expect(unconfirmedPush(lost)).toBe(true);
    expect(unconfirmedPush(unsent)).toBe(false);
  });

  it("pins only the branch for a commit-only chain", async () => {
    const api = deps();
    await runGitChain(api, { threadId: "th_1", action: "commit", status: STATUS });
    expect(api.calls).toContain(
      `commit(Add the widget,true,${JSON.stringify({
        branch: "feature/widget",
        push_remote: null,
        push_url: null,
      })})`,
    );
  });

  it("hands a push remote with no forge repository or default to the dialog, pin kept", async () => {
    const noRepo = withTarget({ repo: null });
    const outcome = await runGitChain(deps(), {
      threadId: "th_1",
      action: "push_pr",
      status: noRepo,
    });
    expect(outcome).toMatchObject({ kind: "needs_pr_details", status: noRepo });
    const noBase = withTarget({ default_branch: null });
    expect(
      await runGitChain(deps(), { threadId: "th_1", action: "pr", status: noBase }),
    ).toMatchObject({ kind: "needs_pr_details", status: noBase });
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
      message: "  Mine  ",
      includeUnstaged: false,
    });
    expect(generateCommitMessage).not.toHaveBeenCalled();
    // A commit-only chain pins the branch, not a remote it never uses.
    const branchOnly = JSON.stringify({
      branch: "feature/widget",
      push_remote: null,
      push_url: null,
    });
    expect(api.calls).toEqual([`commit(Mine,false,${branchOnly})`]);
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
    });
    expect(outcome).toEqual({ kind: "needs_message", done: {} });
    expect(api.calls).toEqual([]);
  });

  it("hands over to the PR dialog after pushing when no PR text comes back", async () => {
    const api = deps({ generatePullRequest: async () => ({ title: "", body: "" }) });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "push_pr",
      status: withTarget({ ahead_of_default: 1 }),
    });
    expect(outcome).toMatchObject({ kind: "needs_pr_details", done: { push: PUSHED } });
    expect(api.calls.some((call) => call.startsWith("openPr"))).toBe(false);
  });

  it("never guesses a base: no default branch hands over to the PR dialog", async () => {
    const generatePullRequest = vi.fn();
    const api = deps({ generatePullRequest });
    const noDefault = withTarget({ default_branch: null });
    const outcome = await runGitChain(api, {
      threadId: "th_1",
      action: "pr",
      status: noDefault,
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
    });
    expect(outcome).toEqual({
      kind: "failed",
      step: "pr",
      error: "rate limited; try again in 40s",
      done: { commit: COMMITTED, push: PUSHED },
    });
  });

  it("describes and commits only the files the person chose", async () => {
    const commit = vi.fn(async () => COMMITTED);
    const generateCommitMessage = vi.fn(async () => ({ message: "x", fallback: false }));
    await runGitChain(deps({ commit, generateCommitMessage }), {
      threadId: "th_1",
      action: "commit",
      status: STATUS,
      includeUnstaged: false,
      paths: ["a.ts", "b.ts"],
      whole: ["a.ts"],
    });
    const target = { branch: "feature/widget", push_remote: null, push_url: null };
    expect(generateCommitMessage).toHaveBeenCalledWith(
      "th_1",
      false,
      target,
      ["a.ts", "b.ts"],
      ["a.ts"],
    );
    expect(commit).toHaveBeenCalledWith("th_1", "x", false, target, ["a.ts", "b.ts"], ["a.ts"]);
  });

  describe("the commit the person saw", () => {
    const SEEN = "a".repeat(40);
    const pins = (calls: string[], name: string) =>
      calls.filter((call) => call.startsWith(`${name}(`)).map((call) => /\{.*\}/.exec(call)?.[0]);
    const pin = (head: string) => ({ head_commit: head, ...PINNED });

    it("is pinned on the commit, and the commit made on everything after it", async () => {
      const api = deps();
      await runGitChain(api, {
        threadId: "th_1",
        action: "commit_push_pr",
        // What the status says after the commit is not what was asked for.
        status: { ...STATUS, head_commit: SEEN },
      });
      expect(pins(api.calls, "generateCommitMessage")).toEqual([JSON.stringify(pin(SEEN))]);
      expect(pins(api.calls, "commit")).toEqual([JSON.stringify(pin(SEEN))]);
      expect(pins(api.calls, "push")).toEqual([JSON.stringify(pin(COMMITTED.commit))]);
      expect(pins(api.calls, "generatePullRequest")).toEqual([
        JSON.stringify(pin(COMMITTED.commit)),
      ]);
      expect(api.calls.at(-1)).toContain(`"head_commit":"${COMMITTED.commit}"`);
    });

    it("is pinned as none on a branch without a commit, never left out", async () => {
      const api = deps();
      await runGitChain(api, {
        threadId: "th_1",
        action: "commit",
        status: { ...STATUS, head_commit: "" },
      });
      expect(api.calls.at(-1)).toContain('"head_commit":""');
    });

    it("is left out all the way when the daemon names none", async () => {
      const api = deps();
      await runGitChain(api, { threadId: "th_1", action: "commit_push_pr", status: STATUS });
      expect(api.calls.join()).not.toContain("head_commit");
    });

    it("stops a push when a hook added a commit of its own, and says what it was pinned to", async () => {
      // The daemon as it is: a push goes out only for the commit it names.
      let head = SEEN;
      const pushed: string[] = [];
      const api = deps({
        commit: async () => {
          head = "f".repeat(40);
          return { ...COMMITTED, status: { ...COMMITTED.status, head_commit: head } };
        },
        push: async (_thread, _upstream, expect) => {
          if (expect.head_commit !== undefined && expect.head_commit !== head) {
            throw new ReinRequestError({ code: "conflict", message: "changed", hint: null });
          }
          pushed.push(head);
          return PUSHED;
        },
      });
      const outcome = await runGitChain(api, {
        threadId: "th_1",
        action: "commit_push_pr",
        status: { ...STATUS, head_commit: SEEN },
      });
      expect(pushed).toEqual([]);
      expect(outcome).toMatchObject({
        kind: "failed",
        step: "push",
        error: "changed",
        refused: pin(COMMITTED.commit),
      });
      expect(api.calls.some((call) => call.startsWith("openPr"))).toBe(false);
    });

    it("goes to the pull request dialog as the commit the chain made", async () => {
      const outcome = await runGitChain(deps(), {
        threadId: "th_1",
        action: "commit_push_pr",
        status: { ...withTarget({ default_branch: null }), head_commit: SEEN },
      });
      expect(outcome).toMatchObject({
        kind: "needs_pr_details",
        status: { head_commit: COMMITTED.commit },
      });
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
      message: "x",
    });
    expect(outcome).toMatchObject({ kind: "failed", error: NO_MESSAGE });
  });
});
