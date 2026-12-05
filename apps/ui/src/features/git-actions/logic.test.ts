import { describe, expect, it } from "vitest";

import type { ForgePrSummary, ForgeRepoRef, GitThreadStatus } from "@/gen";

import {
  buildMenuItems,
  type ForgeContext,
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

function status(overrides: Partial<GitThreadStatus> = {}): GitThreadStatus {
  return {
    branch: "feature/widget",
    upstream: "origin/feature/widget",
    ahead: 0,
    behind: 0,
    staged: EMPTY,
    unstaged: EMPTY,
    untracked: EMPTY,
    operation: null,
    default_branch: "main",
    ahead_of_default: 0,
    push_remote: "origin",
    remote_count: 1,
    ...overrides,
  };
}

/** A status as a daemon from before `push_remote` sends it. */
function olderDaemon(given: GitThreadStatus): GitThreadStatus {
  const older = { ...given };
  delete older.push_remote;
  return older;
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
      "dirty branch without a forge remote",
      status({ untracked: ONE }),
      NONE,
      { kind: "run", action: "commit_push" },
    ],
    [
      "dirty default branch",
      status({ branch: "main", upstream: "origin/main", ahead_of_default: null, staged: ONE }),
      READY,
      { kind: "run", action: "commit_push" },
    ],
    [
      "dirty branch behind its upstream commits only",
      status({ unstaged: ONE, behind: 2 }),
      READY,
      { kind: "run", action: "commit" },
    ],
    [
      "dirty branch with no remote commits only",
      status({ unstaged: ONE, push_remote: null }),
      READY,
      { kind: "run", action: "commit" },
    ],
    [
      "an older daemon without push_remote still pushes",
      olderDaemon(status({ unstaged: ONE })),
      READY,
      { kind: "run", action: "commit_push_pr" },
    ],
    [
      "clean, never pushed, with commits",
      status({ upstream: null, ahead_of_default: 2 }),
      READY,
      { kind: "run", action: "push_pr", label: "pushPr" },
    ],
    [
      "clean, never pushed, nothing on the branch",
      status({ upstream: null, ahead_of_default: 0 }),
      READY,
      { kind: "hint", hint: "noCommits" },
    ],
    [
      "clean, ahead of upstream",
      status({ ahead: 1, ahead_of_default: 3 }),
      READY,
      { kind: "run", action: "push_pr" },
    ],
    [
      "clean, ahead, PR already open",
      status({ ahead: 1, ahead_of_default: 3 }),
      WITH_PR,
      { kind: "run", action: "push", label: "push" },
    ],
    [
      "clean, pushed, PR open",
      status({ ahead_of_default: 3 }),
      WITH_PR,
      { kind: "view_pr", url: PR.web_url, label: "viewPr" },
    ],
    [
      "clean, pushed, no PR yet",
      status({ ahead_of_default: 3 }),
      READY,
      { kind: "run", action: "pr", label: "createPr" },
    ],
    ["clean, pushed, no forge", status({ ahead_of_default: 3 }), NONE, { hint: "upToDate" }],
    ["diverged", status({ ahead: 1, behind: 1 }), READY, { hint: "diverged" }],
    ["behind", status({ behind: 1 }), READY, { hint: "behind" }],
    ["clean with no remote", status({ push_remote: null }), READY, { hint: "noRemote" }],
    [
      "several remotes, none chosen, is not 'no remote'",
      status({ push_remote: null, remote_count: 2 }),
      READY,
      { hint: "ambiguousRemote" },
    ],
    [
      "a dirty branch waits for the forge rather than skipping the PR",
      status({ unstaged: ONE }),
      { kind: "loading" },
      { kind: "hint", label: "commitPushPr", hint: "forgeLoading" },
    ],
    [
      "a branch that was never pushed waits for the forge too",
      status({ upstream: null, ahead_of_default: 2 }),
      { kind: "loading" },
      { kind: "hint", hint: "forgeLoading" },
    ],
    [
      "the default branch does not wait for the forge",
      status({ branch: "main", upstream: "origin/main", ahead_of_default: null, staged: ONE }),
      { kind: "loading" },
      { kind: "run", action: "commit_push" },
    ],
    [
      "ahead of upstream with nothing the base lacks is only a push",
      status({ ahead: 1, ahead_of_default: 0 }),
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
    const items = buildMenuItems(status({ upstream: null, ahead_of_default: 2 }), READY, false);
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
    expect(push(status({ ahead: 1, push_remote: null, remote_count: 2 }))).toBe("ambiguousRemote");
    expect(push(status({ ahead: 1, push_remote: null, remote_count: 0 }))).toBe("noRemote");
  });

  it("names why a PR is off", () => {
    const reason = (forge: ForgeContext, given = status({ ahead_of_default: 1 })) =>
      buildMenuItems(given, forge, false).find((item) => item.id === "pr")?.disabledReason;
    expect(reason(NONE)).toBe("noForge");
    expect(reason({ kind: "none", pushRemote: "z-work" })).toBe("forgeElsewhere");
    expect(reason({ kind: "no_account", repo: REPO })).toBe("noAccount");
    expect(reason({ kind: "error", repo: REPO, message: "boom" })).toBe("forgeError");
    expect(reason({ kind: "loading" })).toBe("forgeLoading");
    expect(reason(READY, status({ branch: "main", ahead_of_default: null }))).toBe("onDefault");
  });

  it("turns every step off while a chain runs", () => {
    for (const item of buildMenuItems(status({ unstaged: ONE, ahead: 1 }), READY, true)) {
      expect(item.disabledReason).toBe("busy");
    }
  });
});

describe("pushesToDefaultBranch", () => {
  it("asks before a chain pushes the default branch", () => {
    const onMain = status({ branch: "main", upstream: "origin/main" });
    expect(pushesToDefaultBranch(onMain, "commit_push")).toBe(true);
    expect(pushesToDefaultBranch(onMain, "commit")).toBe(false);
    expect(pushesToDefaultBranch(status(), "commit_push_pr")).toBe(false);
  });
});
