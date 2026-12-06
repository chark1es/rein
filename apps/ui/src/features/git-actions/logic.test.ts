import { describe, expect, it } from "vitest";

import type { ForgePrSummary, ForgeRepoRef, GitPushTarget, GitThreadStatus } from "@/gen";

import {
  buildMenuItems,
  type ForgeContext,
  forkBaseName,
  isNotARepository,
  pullRequestBase,
  pushesToDefaultBranch,
  resolveQuickAction,
} from "./logic";

const REPO: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const EMPTY = { count: 0, paths: [], truncated: false };
const ONE = { count: 1, paths: ["a.ts"], truncated: false };

/** A pushed feature branch, level with its remote branch, nothing ahead of main. */
function target(overrides: Partial<GitPushTarget> = {}): GitPushTarget {
  return {
    remote: "origin",
    url: "https://github.com/acme/widget.git",
    repo: REPO,
    branch: "feature/widget",
    remote_branch_exists: true,
    ahead: 0,
    behind: 0,
    default_branch: "main",
    ahead_of_default: 0,
    ...overrides,
  };
}

/** A status whose push target is `push` (`null` for none). */
function status(
  overrides: Partial<GitThreadStatus> = {},
  push: Partial<GitPushTarget> | null = {},
): GitThreadStatus {
  const branch = overrides.branch === undefined ? "feature/widget" : overrides.branch;
  const base: GitThreadStatus = {
    branch,
    upstream: "origin/feature/widget",
    ahead: 0,
    behind: 0,
    staged: EMPTY,
    unstaged: EMPTY,
    untracked: EMPTY,
    operation: null,
    default_branch: "main",
    remote_count: 1,
    ...overrides,
  };
  if (push !== null && branch !== null) base.push_target = target({ branch, ...push });
  return base;
}

const PR = {
  repo: REPO,
  number: 12,
  title: "Add the widget",
  state: "open",
  head_branch: "feature/widget",
  base_branch: "main",
  web_url: "https://github.com/acme/widget/pull/12",
} as unknown as ForgePrSummary;

const READY: ForgeContext = { kind: "ready", repo: REPO, openPr: null };
const WITH_PR: ForgeContext = { kind: "ready", repo: REPO, openPr: PR };
const NONE: ForgeContext = { kind: "none" };

describe("resolveQuickAction", () => {
  const cases: Array<[string, GitThreadStatus | null, ForgeContext, unknown]> = [
    ["no status yet", null, READY, { kind: "hint", hint: "loading" }],
    ["detached HEAD", status({ branch: null }), READY, { kind: "hint", hint: "detached" }],
    [
      "rebase in progress",
      status({ operation: "rebase", unstaged: ONE }),
      READY,
      { hint: "operation" },
    ],
    [
      "a rebase detaches HEAD, and the rebase is the reason given",
      status({ branch: null, operation: "rebase" }),
      READY,
      { kind: "hint", hint: "operation" },
    ],
    [
      "dirty feature branch with a forge",
      status({ unstaged: ONE }),
      READY,
      { kind: "run", action: "commit_push_pr", label: "commitPushPr" },
    ],
    [
      "dirty branch with an open PR",
      status({ unstaged: ONE }),
      WITH_PR,
      { kind: "run", action: "commit_push" },
    ],
    [
      "dirty branch whose push URL is no forge",
      status({ untracked: ONE }, { repo: null }),
      { kind: "none", pushRemote: "origin" },
      { kind: "run", action: "commit_push" },
    ],
    [
      "dirty default branch",
      status({ branch: "main", staged: ONE }, { ahead_of_default: null }),
      READY,
      { kind: "run", action: "commit_push" },
    ],
    [
      "dirty branch behind the remote branch it pushes to commits only",
      status({ unstaged: ONE }, { behind: 2 }),
      READY,
      { kind: "run", action: "commit" },
    ],
    [
      "dirty branch with no push target commits only",
      status({ unstaged: ONE }, null),
      READY,
      { kind: "run", action: "commit" },
    ],
    [
      "clean, never pushed, with commits",
      status({ upstream: null }, { remote_branch_exists: false, ahead_of_default: 2 }),
      READY,
      { kind: "run", action: "push_pr", label: "pushPr" },
    ],
    [
      "clean, never pushed, nothing on the branch",
      status({ upstream: null }, { remote_branch_exists: false, ahead_of_default: 0 }),
      READY,
      { kind: "hint", hint: "noCommits" },
    ],
    [
      "clean, ahead of the remote branch",
      status({}, { ahead: 1, ahead_of_default: 3 }),
      READY,
      { kind: "run", action: "push_pr" },
    ],
    [
      "clean, ahead, PR already open",
      status({}, { ahead: 1, ahead_of_default: 3 }),
      WITH_PR,
      { kind: "run", action: "push", label: "push" },
    ],
    [
      "clean, pushed, PR open",
      status({}, { ahead_of_default: 3 }),
      WITH_PR,
      { kind: "view_pr", url: PR.web_url, label: "viewPr" },
    ],
    [
      "clean, pushed, no PR yet",
      status({}, { ahead_of_default: 3 }),
      READY,
      { kind: "run", action: "pr", label: "createPr" },
    ],
    ["clean, pushed, no forge", status({}, { ahead_of_default: 3 }), NONE, { hint: "upToDate" }],
    ["diverged", status({}, { ahead: 1, behind: 1 }), READY, { hint: "diverged" }],
    ["behind", status({}, { behind: 1 }), READY, { hint: "behind" }],
    ["clean with no remote", status({ remote_count: 0 }, null), READY, { hint: "noRemote" }],
    [
      "several remotes, none chosen, is not 'no remote'",
      status({ remote_count: 2 }, null),
      READY,
      { hint: "ambiguousRemote" },
    ],
    [
      // The tracking upstream (origin/main) moved, but the push lands on
      // origin/feature, which is level: the push is offered.
      "behind its tracking upstream, level with where it pushes",
      status({ upstream: "origin/main", behind: 1 }, { ahead: 1, ahead_of_default: 2 }),
      READY,
      { kind: "run", action: "push_pr" },
    ],
    [
      "a dirty branch waits for the forge rather than skipping the PR",
      status({ unstaged: ONE }),
      { kind: "loading" },
      { kind: "hint", label: "commitPushPr", hint: "forgeLoading" },
    ],
    [
      "a branch that was never pushed waits for the forge too",
      status({ upstream: null }, { remote_branch_exists: false, ahead_of_default: 2 }),
      { kind: "loading" },
      { kind: "hint", hint: "forgeLoading" },
    ],
    [
      "the default branch does not wait for the forge",
      status({ branch: "main", staged: ONE }, { ahead_of_default: null }),
      { kind: "loading" },
      { kind: "run", action: "commit_push" },
    ],
    [
      "ahead of its remote branch with nothing the base lacks is only a push",
      status({}, { ahead: 1, ahead_of_default: 0 }),
      READY,
      { kind: "run", action: "push", label: "push" },
    ],
  ];

  it.each(cases)("%s", (_name, given, forge, expected) => {
    expect(resolveQuickAction(given, forge)).toMatchObject(expected as object);
  });

  it("says the status is unavailable when the read failed", () => {
    expect(resolveQuickAction(null, READY, "not a git repository")).toMatchObject({
      kind: "hint",
      hint: "unavailable",
    });
  });
});

describe("buildMenuItems", () => {
  it("offers each step with the reason a step is off", () => {
    const items = buildMenuItems(status(), READY, false);
    expect(items).toEqual([
      { id: "commit", disabledReason: "clean" },
      { id: "push", disabledReason: "nothingToPush" },
      { id: "pr", action: "pr", disabledReason: "noCommits" },
    ]);
  });

  it("creates the PR with a push first when the branch was never pushed", () => {
    const items = buildMenuItems(
      status({ upstream: null }, { remote_branch_exists: false, ahead_of_default: 2 }),
      READY,
      false,
    );
    expect(items.find((item) => item.id === "pr")).toEqual({
      id: "pr",
      action: "push_pr",
      disabledReason: null,
    });
  });

  it("views an open PR instead of creating one", () => {
    const items = buildMenuItems(status({ unstaged: ONE }), WITH_PR, false);
    expect(items.map((item) => item.id)).toEqual(["commit", "push", "view_pr"]);
    expect(items[0]).toEqual({ id: "commit", disabledReason: null });
  });

  it("names a rebase rather than the detached HEAD it leaves", () => {
    const items = buildMenuItems(status({ branch: null, operation: "rebase" }), READY, false);
    for (const item of items) expect(item.disabledReason).toBe("operation");
  });

  it("tells several remotes without origin apart from no remote", () => {
    const push = (given: GitThreadStatus) =>
      buildMenuItems(given, READY, false).find((item) => item.id === "push")?.disabledReason;
    expect(push(status({ remote_count: 2 }, null))).toBe("ambiguousRemote");
    expect(push(status({ remote_count: 0 }, null))).toBe("noRemote");
  });

  it("judges push against the remote branch it lands on, not the tracking upstream", () => {
    const push = buildMenuItems(
      status({ upstream: "origin/main", behind: 3 }, { ahead: 1 }),
      READY,
      false,
    ).find((item) => item.id === "push");
    expect(push?.disabledReason).toBeNull();
  });

  it("names why a PR is off", () => {
    const reason = (forge: ForgeContext, given = status({}, { ahead_of_default: 1 })) =>
      buildMenuItems(given, forge, false).find((item) => item.id === "pr")?.disabledReason;
    expect(reason(NONE)).toBe("noForge");
    expect(reason({ kind: "none", pushRemote: "z-work" })).toBe("forgeElsewhere");
    expect(reason({ kind: "no_account", repo: REPO })).toBe("noAccount");
    expect(reason({ kind: "error", repo: REPO, message: "boom" })).toBe("forgeError");
    expect(reason({ kind: "loading" })).toBe("forgeLoading");
    expect(reason(READY, status({ branch: "main" }, { ahead_of_default: null }))).toBe("onDefault");
  });

  it("turns every step off while a chain runs", () => {
    for (const item of buildMenuItems(status({ unstaged: ONE }, { ahead: 1 }), READY, true)) {
      expect(item.disabledReason).toBe("busy");
    }
  });
});

describe("pushesToDefaultBranch", () => {
  it("asks before a chain pushes the push remote's default branch", () => {
    const onMain = status({ branch: "main" }, { ahead_of_default: null });
    expect(pushesToDefaultBranch(onMain, "commit_push")).toBe(true);
    expect(pushesToDefaultBranch(onMain, "commit")).toBe(false);
    expect(pushesToDefaultBranch(status(), "commit_push_pr")).toBe(false);
  });

  it("reads the default from the push remote, whatever it is called", () => {
    // A clone whose remote is `work` and whose default is `trunk`: the old
    // origin/HEAD lookup found no default and skipped the question.
    const trunk = status(
      { branch: "trunk", default_branch: null },
      { remote: "work", default_branch: "trunk", ahead_of_default: null },
    );
    expect(pushesToDefaultBranch(trunk, "push")).toBe(true);
  });
});

describe("isNotARepository", () => {
  it("recognises the daemon's not-a-repository error and nothing else", () => {
    expect(isNotARepository("/w/notes is not inside a git working tree")).toBe(true);
    expect(isNotARepository("fatal: not a git repository (or any parent)")).toBe(true);
    expect(isNotARepository("git status timed out")).toBe(false);
    expect(isNotARepository(null)).toBe(false);
  });
});

describe("a fork's pull request base", () => {
  const FORK: ForgeRepoRef = { ...REPO, owner: "alice", repo: "fork" };
  const PARENT: ForgeRepoRef = { ...REPO, owner: "acme", repo: "parent" };
  const fork = (pr: Partial<NonNullable<GitPushTarget["pr_base"]>> = {}) =>
    status(
      {},
      {
        repo: FORK,
        url: "https://github.com/alice/fork.git",
        ahead: 0,
        ahead_of_default: 0,
        pr_base: {
          remote: "upstream",
          repo: PARENT,
          default_branch: "main",
          ahead_of_default: 3,
          ...pr,
        },
      },
    );

  it("opens on the main project's default branch with the fork owner's head", () => {
    const fromFork = fork().push_target;
    if (!fromFork) throw new Error("a push target");
    expect(pullRequestBase(fromFork)).toEqual({
      repo: PARENT,
      branch: "main",
      headOwner: "alice",
      aheadOfDefault: 3,
    });
    expect(forkBaseName(fork())).toBe("acme/parent");
  });

  it("stays on the push repository for a branch that is not in a fork", () => {
    const plain = status().push_target;
    if (!plain) throw new Error("a push target");
    expect(pullRequestBase(plain)).toEqual({
      repo: REPO,
      branch: "main",
      headOwner: null,
      aheadOfDefault: 0,
    });
    expect(forkBaseName(status())).toBeNull();
  });

  it("counts commits against the main project, not the fork's own default", () => {
    // Level with the fork's main, but three commits the main project lacks.
    const ready: ForgeContext = { kind: "ready", repo: PARENT, openPr: null };
    expect(resolveQuickAction(fork(), ready)).toEqual({
      kind: "run",
      action: "pr",
      label: "createPr",
    });
    expect(resolveQuickAction(fork({ ahead_of_default: 0 }), ready)).toMatchObject({
      kind: "hint",
    });
  });

  it("still asks before pushing the fork's own default branch", () => {
    const onMain = status(
      { branch: "main" },
      {
        repo: FORK,
        ahead_of_default: null,
        pr_base: { remote: "upstream", repo: PARENT, default_branch: "main", ahead_of_default: 2 },
      },
    );
    expect(pushesToDefaultBranch(onMain, "commit_push")).toBe(true);
  });
});
