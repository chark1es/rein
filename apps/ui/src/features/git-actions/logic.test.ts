import { describe, expect, it } from "vitest";

import type {
  ForgePrSummary,
  ForgeRepoInfo,
  ForgeRepoRef,
  GitPushTarget,
  GitThreadStatus,
} from "@/gen";

import {
  buildMenuItems,
  type ConfirmedBase,
  commitSelection,
  confirmBase,
  destinationGap,
  type ForgeContext,
  forkBaseName,
  isNotARepository,
  lostExclusions,
  movedFrom,
  movedSince,
  pullRequestBase,
  pushesToDefaultBranch,
  resolveQuickAction,
  unreadAction,
  unreadMenu,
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
  it("keeps a locked status readable and disables every write", () => {
    const locked = status({ index_lock: "/repo/.git/index.lock", staged: ONE, can_pull: true });
    expect(resolveQuickAction(locked, READY)).toMatchObject({ hint: "indexLocked" });
    for (const item of buildMenuItems(locked, READY, false)) {
      expect(item.disabledReason).toBe("indexLocked");
    }
  });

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
  const CANDIDATE = {
    remote: "upstream",
    repo: PARENT,
    default_branch: "main",
    ahead_of_default: 3,
  };
  /** A fork's status; `parentAhead` is what the parent's default lacks. */
  const forkStatus = (branch = "feature/widget", parentAhead: number | null = 3) =>
    status(
      { branch },
      {
        repo: FORK,
        url: "https://github.com/alice/fork.git",
        ahead: 0,
        ahead_of_default: 0,
        pr_candidates: [{ ...CANDIDATE, ahead_of_default: parentAhead }],
      },
    );
  const confirmed = (overrides: Partial<ConfirmedBase> = {}): ForgeContext => ({
    kind: "ready",
    repo: PARENT,
    openPr: null,
    base: {
      repo: PARENT,
      branch: "main",
      remote: "upstream",
      headOwner: "alice",
      ...overrides,
    },
    pushDefault: "main",
  });
  /** The forge was asked and confirmed nothing (not a fork, or no such remote). */
  const unconfirmed: ForgeContext = {
    kind: "ready",
    repo: FORK,
    openPr: null,
    base: null,
    pushDefault: "main",
  };

  it("opens on the confirmed main project's default branch with the fork owner's head", () => {
    const target = forkStatus().push_target;
    if (!target) throw new Error("a push target");
    expect(pullRequestBase(target, confirmed())).toEqual({
      repo: PARENT,
      branch: "main",
      headOwner: "alice",
      remote: "upstream",
      aheadOfDefault: 3,
    });
    expect(forkBaseName(confirmed())).toBe("acme/parent");
  });

  it("stays on the push repository when the forge confirms no parent", () => {
    // An `upstream` remote alone (an unrelated project, a collaborator's
    // fork) never makes a base.
    const target = forkStatus().push_target;
    if (!target) throw new Error("a push target");
    expect(pullRequestBase(target, unconfirmed)).toEqual({
      repo: FORK,
      branch: "main",
      headOwner: null,
      remote: null,
      aheadOfDefault: 0,
    });
    expect(forkBaseName(unconfirmed)).toBeNull();
    expect(forkBaseName({ kind: "loading" })).toBeNull();
  });

  it("counts commits against the main project, not the fork's own default", () => {
    // Level with the fork's main, but three commits the main project lacks.
    expect(resolveQuickAction(forkStatus(), confirmed())).toEqual({
      kind: "run",
      action: "pr",
      label: "createPr",
    });
    expect(resolveQuickAction(forkStatus("feature/widget", 0), confirmed())).toMatchObject({
      kind: "hint",
    });
  });

  it("treats an unknown main-project count as unknown, not the fork's own count", () => {
    // The fork's own count is 0; that says nothing about the main project.
    const items = buildMenuItems(forkStatus("feature/widget", null), confirmed(), false);
    expect(items.find((item) => item.id === "pr")?.disabledReason).toBeNull();
  });

  it("asks before pushing the fork's own default branch, as the forge names it", () => {
    // With `pushurl`, origin/HEAD is the main project's `main`; the fork's
    // own default is `trunk`, which only the forge knows.
    const onTrunk = status({ branch: "trunk" }, { repo: FORK, default_branch: "main" });
    const trunkFork: ForgeContext = { ...unconfirmed, pushDefault: "trunk" };
    expect(pushesToDefaultBranch(onTrunk, "push", trunkFork)).toBe(true);
    const onMain = status({ branch: "main" }, { repo: FORK, default_branch: "main" });
    expect(pushesToDefaultBranch(onMain, "push", trunkFork)).toBe(false);
  });

  it("reads the main-project count from each new status, not the first forge answer", () => {
    // The forge answered while the branch had nothing the parent lacked; a
    // commit since then shows up in the next status, and the button follows.
    const forge = confirmed();
    expect(resolveQuickAction(forkStatus("feature/widget", 0), forge)).toMatchObject({
      kind: "hint",
    });
    expect(resolveQuickAction(forkStatus("feature/widget", 1), forge)).toEqual({
      kind: "run",
      action: "pr",
      label: "createPr",
    });
  });

  it("drops the local count when the remote's default is not the forge's", () => {
    const stale = status(
      {},
      {
        repo: FORK,
        pr_candidates: [{ ...CANDIDATE, default_branch: "master", ahead_of_default: 2 }],
      },
    ).push_target;
    if (!stale) throw new Error("a push target");
    expect(pullRequestBase(stale, confirmed()).aheadOfDefault).toBeNull();
  });

  it("offers a request from the fork's default branch into a confirmed main project", () => {
    const onMain = forkStatus("main");
    expect(resolveQuickAction(onMain, confirmed())).toEqual({
      kind: "run",
      action: "pr",
      label: "createPr",
    });
    // Nothing the main project lacks: no request, and none without a base.
    expect(resolveQuickAction(forkStatus("main", 0), confirmed())).toMatchObject({
      kind: "hint",
    });
    const items = buildMenuItems(onMain, unconfirmed, false);
    expect(items.find((item) => item.id === "pr")?.disabledReason).toBe("onDefault");
  });
});

describe("confirmBase", () => {
  const FORK: ForgeRepoRef = { ...REPO, owner: "alice", repo: "fork" };
  const PARENT: ForgeRepoRef = { ...REPO, owner: "acme", repo: "parent" };
  const BOB: ForgeRepoRef = { ...REPO, owner: "bob", repo: "fork" };
  const target = (candidates: NonNullable<GitPushTarget["pr_candidates"]>): GitPushTarget => ({
    remote: "origin",
    url: "https://github.com/alice/fork.git",
    repo: FORK,
    branch: "feature",
    remote_branch_exists: false,
    ahead: 0,
    behind: 0,
    default_branch: "main",
    ahead_of_default: 0,
    pr_candidates: candidates,
  });
  const info = (parent: ForgeRepoRef | null, parentDefault = "main"): ForgeRepoInfo => ({
    repo: FORK,
    default_branch: "main",
    parent: parent ? { repo: parent, default_branch: parentDefault } : null,
  });

  it("takes only the candidate the forge names as the parent", () => {
    const both = target([
      { remote: "bob", repo: BOB, default_branch: "main", ahead_of_default: 1 },
      { remote: "upstream", repo: PARENT, default_branch: "main", ahead_of_default: 2 },
    ]);
    expect(confirmBase(both, info(PARENT))).toEqual({
      repo: PARENT,
      branch: "main",
      remote: "upstream",
      headOwner: "alice",
    });
    expect(confirmBase(both, info(null))).toBeNull();
    expect(confirmBase(target([]), info(PARENT))).toBeNull();
  });
});

describe("split fetch and push URLs", () => {
  const FORK: ForgeRepoRef = { ...REPO, owner: "alice", repo: "fork" };
  const PARENT: ForgeRepoRef = { ...REPO, owner: "acme", repo: "parent" };
  /**
   * `origin` fetches acme/parent and pushes to alice/fork, on `main`. The
   * parent moved on: origin/main reads "ahead 1, behind 1", which says
   * nothing about the fork.
   */
  const split = (overrides: Partial<GitPushTarget> = {}) =>
    status(
      { branch: "main" },
      {
        repo: FORK,
        url: "https://github.com/alice/fork.git",
        ahead: 1,
        behind: 1,
        default_branch: "main",
        ahead_of_default: 1,
        counts_unknown: true,
        pr_candidates: [
          { remote: "origin", repo: PARENT, default_branch: "main", ahead_of_default: 1 },
        ],
        ...overrides,
      },
    );
  const confirmedParent: ForgeContext = {
    kind: "ready",
    repo: PARENT,
    openPr: null,
    base: { repo: PARENT, branch: "main", remote: "origin", headOwner: "alice" },
    pushDefault: "trunk",
  };

  it("never reads the fetch repository's counts as behind", () => {
    // alice:main into acme/parent:main is offered; the open pushes first
    // when the daemon's probe says the fork needs it.
    expect(resolveQuickAction(split(), confirmedParent)).toEqual({
      kind: "run",
      action: "pr",
      label: "createPr",
    });
    const items = buildMenuItems(split(), confirmedParent, false);
    expect(items.find((item) => item.id === "push")?.disabledReason).toBeNull();
    expect(items.find((item) => item.id === "pr")).toMatchObject({
      action: "pr",
      disabledReason: null,
    });
    // Without a request to open, the push is offered and git answers for it.
    const noParent: ForgeContext = { ...confirmedParent, repo: FORK, base: null };
    expect(resolveQuickAction(split(), noParent)).toEqual({
      kind: "run",
      action: "push",
      label: "push",
    });
  });

  it("asks before any push while the fork's own default branch is unknown", () => {
    // origin/HEAD is the parent's `main`; the fork's default only the forge
    // knows. Loading or failed: ask, whatever the branch.
    const onTrunk = split();
    expect(pushesToDefaultBranch(onTrunk, "push", { kind: "loading" })).toBe(true);
    expect(
      pushesToDefaultBranch(onTrunk, "push", { kind: "error", repo: FORK, message: "timed out" }),
    ).toBe(true);
    // Once the forge says `trunk`, a push from `main` is not to the default.
    expect(pushesToDefaultBranch(onTrunk, "push", confirmedParent)).toBe(false);
    // The forge's default survives a failed request lookup.
    expect(
      pushesToDefaultBranch(onTrunk, "push", {
        kind: "error",
        repo: PARENT,
        message: "rate limited",
        pushDefault: "main",
      }),
    ).toBe(true);
    // Without a forge repository there is no fork and no question (split
    // URLs of a host the table does not know push as before).
    const noForge = split({ repo: null });
    expect(pushesToDefaultBranch(noForge, "push", { kind: "loading" })).toBe(false);
    // A remote that fetches and pushes the same repository keeps its HEAD.
    const plain = status({ branch: "feature/widget" }, { default_branch: "main" });
    expect(pushesToDefaultBranch(plain, "push", { kind: "loading" })).toBe(false);
  });
});

describe("pull", () => {
  const behind = (overrides: Partial<GitPushTarget> = {}, more: Partial<GitThreadStatus> = {}) =>
    status({ can_pull: true, ...more }, { behind: 2, ...overrides });

  it("is the one action for a clean branch that is only behind", () => {
    expect(resolveQuickAction(behind(), READY)).toEqual({ kind: "pull", label: "pull" });
    expect(resolveQuickAction(behind({ ahead: 1 }), READY)).toMatchObject({ hint: "diverged" });
    // Uncommitted work is committed first; the menu still offers the pull.
    expect(resolveQuickAction(behind({}, { unstaged: ONE }), READY)).toMatchObject({
      action: "commit",
    });
    // An older daemon cannot pull, so the hint stays.
    expect(resolveQuickAction(status({}, { behind: 2 }), READY)).toMatchObject({ hint: "behind" });
  });

  it("has a menu row that says why it is off, and none on an older daemon", () => {
    const row = (given: GitThreadStatus) =>
      buildMenuItems(given, READY, false).find((item) => item.id === "pull");
    expect(row(behind())?.disabledReason).toBeNull();
    expect(row(behind({}, { unstaged: ONE }))?.disabledReason).toBeNull();
    expect(row(behind({ ahead: 1 }))?.disabledReason).toBe("diverged");
    expect(row(behind({ behind: 0 }))?.disabledReason).toBe("nothingToPull");
    expect(row(behind({ counts_unknown: true }))?.disabledReason).toBe("nothingToPull");
    expect(row(behind({}, { operation: "merge" }))?.disabledReason).toBe("operation");
    expect(row(status({}, { behind: 2 }))).toBeUndefined();
  });
});

describe("commitSelection", () => {
  const list = (...paths: string[]) => ({ count: paths.length, paths, truncated: false });
  const given = status({
    staged: list("a.ts", "new.ts"),
    unstaged: list("a.ts", "b.ts"),
    untracked: list("c.ts"),
    staged_renames: [{ from: "old.ts", to: "new.ts" }],
  });

  it("asks for everything while nothing that is offered was taken out", () => {
    expect(commitSelection(given, true, []).paths).toBeNull();
    // Not on offer without unstaged changes, so it changes nothing.
    expect(commitSelection(given, false, ["b.ts", "gone.ts"]).paths).toBeNull();
  });

  it("names both sides of a rename and warns about partly staged files", () => {
    expect(commitSelection(given, true, ["c.ts"])).toEqual({
      selectable: true,
      paths: ["a.ts", "new.ts", "b.ts", "old.ts"],
      none: false,
      whole: [],
      unchosen: null,
    });
    expect(commitSelection(given, false, ["new.ts"])).toMatchObject({
      paths: ["a.ts"],
      whole: ["a.ts"],
    });
    expect(commitSelection(given, false, ["a.ts", "new.ts"])).toMatchObject({ none: true });
  });

  it("points out a new file where a chosen rename or deletion took one away", () => {
    // `old.ts` was renamed away and `gone.ts` deleted, both staged; new files took their paths.
    const replaced = status({
      staged: list("a.ts", "new.ts", "gone.ts"),
      unstaged: list(),
      untracked: list("gone.ts", "old.ts/index.ts"),
      staged_renames: [{ from: "old.ts", to: "new.ts" }],
    });
    const found = (includeUnstaged: boolean, ...out: string[]) =>
      commitSelection(replaced, includeUnstaged, out).unchosen;
    expect(found(true, "old.ts/index.ts")).toBe("old.ts/index.ts");
    // Its box is checked, and the folder stands for the file it replaced.
    expect(found(true, "a.ts")).toBeNull();
    // Without the rename, the folder still removes the old file.
    expect(found(true, "new.ts")).toBe("old.ts");
    // With unstaged changes a deleted path's box is the new file's as well.
    expect(found(false, "a.ts", "new.ts")).toBe("gone.ts");
    expect(found(true, "a.ts", "new.ts", "old.ts/index.ts")).toBeNull();
    // Everything on offer is a commit of the index or of the whole workspace.
    expect(found(true)).toBeNull();
    expect(found(false)).toBeNull();
  });

  it("points out what a file and a folder in each other's place take along", () => {
    const found = (of: Partial<GitThreadStatus>, chosen: string[], includeUnstaged = true) => {
      const one = status({
        staged: list(),
        unstaged: list(),
        untracked: list(),
        staged_renames: [],
        ...of,
      });
      const rows = [one.staged, one.unstaged, one.untracked].flatMap((set) => set.paths);
      return commitSelection(
        one,
        includeUnstaged,
        rows.filter((path) => !chosen.includes(path)),
      ).unchosen;
    };

    // The file `config` became a folder with two new files.
    for (const deletion of ["staged", "unstaged"] as const) {
      const folder = {
        [deletion]: list("config"),
        untracked: list("config/local.txt", "config/kept.txt"),
      };
      expect(found(folder, ["config"])).toBe("config/local.txt");
      expect(found(folder, ["config/kept.txt"])).toBe("config");
      expect(found(folder, ["config", "config/kept.txt"])).toBeNull();
    }
    // Staged too, and with unstaged changes off.
    const stagedFolder = { staged: list("config", "config/local.txt") };
    expect(found(stagedFolder, ["config"])).toBe("config/local.txt");
    expect(found(stagedFolder, ["config"], false)).toBe("config/local.txt");
    // One of its files is chosen: left to the daemon, which sees the disk.
    const both = { staged: list("config", "config/local.txt", "config/kept.txt") };
    expect(found(both, ["config", "config/kept.txt"], false)).toBeNull();

    // The folder `dir` became a file.
    const file = { unstaged: list("dir/a", "dir/b"), untracked: list("dir") };
    expect(found(file, ["dir"])).toBe("dir/a");
    expect(found(file, ["dir", "dir/a"])).toBe("dir/b");
    expect(found(file, ["dir/a"])).toBeNull();

    // A folder in the place of a file whose rename was not chosen.
    const renamed = {
      staged: list("new"),
      untracked: list("old/x"),
      staged_renames: [{ from: "old", to: "new" }],
    };
    expect(found(renamed, ["old/x"])).toBe("old");

    // A nested repository where a file was: one choice, recorded at `dep`.
    const nested = { staged: list("a.ts", "dep"), untracked: list("dep/") };
    expect(found(nested, ["dep"])).toBe("dep/");
    expect(found(nested, ["dep/"])).toBeNull();
    // A name that only starts the same is another file.
    expect(found({ staged: list("config"), untracked: list("config.ts") }, ["config"])).toBeNull();
  });

  it("offers no choice when a list was cut short or the daemon is older", () => {
    const cut = { ...given, untracked: { count: 200, paths: ["c.ts"], truncated: true } };
    const { staged_renames: _, ...older } = given;
    for (const one of [cut, older]) {
      expect(commitSelection(one, true, ["a.ts"])).toMatchObject({
        selectable: false,
        paths: null,
      });
    }
  });
});

describe("files left out of a commit that nothing can be chosen from", () => {
  const list = (...paths: string[]) => ({ count: paths.length, paths, truncated: false });
  const cut = (...paths: string[]) => ({ count: 400, paths, truncated: true });
  const now = (change: Partial<GitThreadStatus>) =>
    status({
      staged: list("app.ts", "private.env"),
      unstaged: list(),
      untracked: list(),
      staged_renames: [],
      ...change,
    });
  const out = ["private.env"];

  it("are kept out by name while the lists they can be in are whole", () => {
    const many = now({ untracked: cut("a.txt") });
    expect(commitSelection(many, false, out).paths).toEqual(["app.ts"]);
    expect(lostExclusions(many, false, out)).toEqual([]);
  });

  it.each([
    ["new files are on offer and cut short", now({ untracked: cut("a.txt") }), true],
    ["the staged files are cut short", now({ staged: cut("app.ts") }), false],
    [
      "an older daemon takes no choice",
      (({ staged_renames: _, ...older }) => older)(now({})) as GitThreadStatus,
      false,
    ],
  ])("are said to be lost when %s, never taken without a word", (_when, given, unstaged) => {
    expect(lostExclusions(given, unstaged, out)).toEqual(out);
    expect(lostExclusions(given, unstaged, [])).toEqual([]);
  });

  it("hold back the staged files alone too, where those cannot be named", () => {
    // By name git would take all of `app.ts`, of which only a part is staged. And
    // `private.env` can be staged again before the daemon looks.
    const partly = now({ staged: list("app.ts"), unstaged: list("app.ts", "private.env") });
    expect(commitSelection(partly, false, out).paths).toBeNull();
    expect(lostExclusions(partly, false, out)).toEqual(out);
    expect(lostExclusions(partly, false, [])).toEqual([]);
    expect(lostExclusions(now({ staged: list() }), false, out)).toEqual(out);
  });

  it("stay out by name when they are not among the changes just now", () => {
    const gone = now({ staged: list("app.ts") });
    expect(commitSelection(gone, true, out).paths).toEqual(["app.ts"]);
    expect(commitSelection(gone, true, []).paths).toBeNull();
  });

  it("wait for a word where the others cannot be named, though they are not there just now", () => {
    // `old.ts` was renamed away, and a new file is in its place: by name it would come along.
    const along = now({
      staged: list("new.ts"),
      untracked: list("old.ts"),
      staged_renames: [{ from: "old.ts", to: "new.ts" }],
    });
    expect(commitSelection(along, true, out).paths).toBeNull();
    expect(lostExclusions(along, true, out)).toEqual(out);
    expect(lostExclusions(along, true, [])).toEqual([]);
  });

  it("are not taken by a commit of everything while there is nothing", () => {
    const empty = now({ staged: list() });
    expect(commitSelection(empty, true, out)).toMatchObject({ paths: [], none: true });
    expect(commitSelection(empty, true, [])).toMatchObject({ paths: null, none: false });
  });
});

describe("what is not as the person saw it", () => {
  const seen: GitThreadStatus = {
    branch: "feature/widget",
    head_commit: "a".repeat(40),
    upstream: null,
    ahead: 0,
    behind: 0,
    staged: EMPTY,
    unstaged: ONE,
    untracked: EMPTY,
    operation: null,
    default_branch: "main",
    push_target: target(),
  };
  const { head_commit: _, ...older } = seen;

  it.each([
    ["another branch", { branch: "main" }, "branch"],
    ["no branch", { branch: null }, "branch"],
    ["another commit", { head_commit: "b".repeat(40) }, "commit"],
    ["the first commit", { head_commit: "" }, "commit"],
    ["another remote", { push_target: target({ remote: "fork" }) }, "remote"],
    ["another address", { push_target: target({ url: "https://example.com/x" }) }, "remote"],
  ] as const)("notices %s", (_what, change, moved) => {
    const now = { ...seen, ...change };
    expect(movedSince(seen, now)).toBe(moved);
    const pin = {
      head_commit: seen.head_commit as string,
      branch: "feature/widget",
      push_remote: "origin",
      push_url: target().url,
    };
    expect(movedFrom(pin, now)).toBe(moved);
  });

  it("takes changed files and counts for the same thing, and an older daemon's silence", () => {
    expect(movedSince(seen, { ...seen, unstaged: EMPTY, ahead: 3 })).toBeNull();
    expect(movedSince(seen, { ...older, unstaged: EMPTY })).toBeNull();
    expect(movedSince(older, seen)).toBeNull();
    // A commit alone goes nowhere, so where a push would go is no matter.
    const pin = { branch: "feature/widget", push_remote: null, push_url: null };
    expect(movedFrom(pin, { ...seen, push_target: target({ remote: "fork" }) })).toBeNull();
  });

  it("tells no remote, several, and one that cannot be confirmed apart", () => {
    const { push_target: _target, ...nowhere } = seen;
    const gap = (remote_count?: number | null) =>
      destinationGap(remote_count === undefined ? nowhere : { ...nowhere, remote_count });
    expect(gap(0)).toBe("none");
    // It is there, with several push addresses for one.
    expect(gap(1)).toBe("unconfirmed");
    expect(gap(2)).toBe("several");
    expect(gap(null)).toBe("unconfirmed");
    expect(
      resolveQuickAction({ ...nowhere, unstaged: EMPTY, remote_count: 1 }, { kind: "none" }),
    ).toMatchObject({ hint: "unconfirmedRemote" });
  });

  it("offers nothing from a status that is from before the push, and keeps its words", () => {
    expect(unreadAction({ kind: "run", action: "push_pr", label: "pushPr" })).toEqual({
      kind: "hint",
      label: "pushPr",
      hint: "unread",
    });
    const view = { kind: "view_pr", url: "u", label: "viewPr" } as const;
    expect(unreadAction(view)).toBe(view);
    const off = unreadMenu([
      { id: "commit", disabledReason: null },
      { id: "push", disabledReason: null },
      { id: "pull", disabledReason: "nothingToPull" },
    ]).map((item) => item.disabledReason);
    expect(off).toEqual([null, "unread", "nothingToPull"]);
  });
});
